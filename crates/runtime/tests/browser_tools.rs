//! The `codebot_browser` router and `suggest_marketplace_app` against the TypeScript: `tests/fixtures/browser-tools.json`
//! is recorded by `tools/record-browser-tools.ts` from the real `CodeBotToolRouter.handle`. Each scenario runs here on
//! fakes built from the same state; the answers, the logged side effects and the saved screenshot files must be the
//! same. A scenario with `abort: "during"` cancels the request once the fake that waits was reached, after logging what
//! the TypeScript logs then (the `abort` mark and `attention.cancelRequest`, which the caller of the router runs).

use codebot_runtime::tool_catalog::{Gate, browser_tools_primer};
use codebot_runtime::tools::net::browser::client::{
    ClientAgent, ClientBrowser, ClientBrowserFailed, ClientBrowserResult, ClientFailureCode,
    SharedChrome,
};
use codebot_runtime::tools::net::browser::router::{
    BrowserAttention, BrowserHostPort, BrowserPrimer, BrowserRouter, BrowserToolsHost, CardVault,
    ChannelBrowser, DynamicToolHooks, KnownAgent, RequestedByPerson, TurnDelivery,
};
use codebot_runtime::tools::net::marketplace::{
    MarketplaceAppServer, MarketplaceHost, MarketplaceTools, MessagingConnection,
};
use codebot_runtime::tools::net::mcp::{
    McpCallAnswer, McpHost, McpProbeOutcome, McpServerConfig, McpSignInState, McpTools,
    SignInOffer, SystemCard,
};
use codebot_runtime::tools::net::{
    Approval, ApprovalOptions, BoxFuture, Decision, NetOutcome, NetRouter, NetRouterHost,
};
use codebot_runtime::tools::{ToolCall, ToolError};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

fn fixture() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/browser-tools.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("fixture JSON")
}

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    Box::pin(async move { value })
}

fn ok(text: &str) -> Value {
    json!({ "success": true, "contentItems": [{ "type": "inputText", "text": text }] })
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

/// The fakes of one scenario: one state, one effect log.
struct Core {
    state: Value,
    workspace: PathBuf,
    effects: Mutex<Vec<Value>>,
    client_answers: Mutex<VecDeque<Value>>,
    cancel: CancellationToken,
    /// Notified when a fake starts to wait (`hang` or `afterAbort`).
    waiting: Notify,
}

#[derive(Clone)]
struct Fake(Arc<Core>);

impl Fake {
    fn st(&self) -> &Value {
        &self.0.state
    }
    fn flag(&self, key: &str) -> bool {
        self.st()[key] == json!(true)
    }
    fn log(&self, name: &str, value: Option<Value>) {
        let entry = match value {
            Some(value) => json!([name, value]),
            None => json!([name]),
        };
        self.0.effects.lock().unwrap().push(entry);
    }
    fn workspace_path(&self) -> String {
        let workspace = self.0.workspace.to_string_lossy().into_owned();
        if self.flag("workspaceDots") {
            format!("{workspace}//./more/..")
        } else {
            workspace
        }
    }

    /// `answer(value, aborted, fallback)` of the recorder.
    fn answer<'a>(&'a self, key: &str, fallback: Value) -> BoxFuture<'a, Result<Value, ToolError>> {
        let value = self.st().get(key).cloned();
        Box::pin(async move {
            match value {
                Some(Value::String(mode)) if mode == "hang" => {
                    self.0.waiting.notify_one();
                    std::future::pending::<()>().await;
                    unreachable!()
                }
                Some(Value::String(mode)) if mode == "afterAbort" => {
                    self.0.waiting.notify_one();
                    self.0.cancel.cancelled().await;
                    Ok(fallback)
                }
                Some(Value::Object(map)) if map.contains_key("fail") => {
                    Err(ToolError::failed(map["fail"].as_str().unwrap_or_default()))
                }
                None => Ok(fallback),
                Some(value) => Ok(value),
            }
        })
    }

    fn deliveries(&self) -> Vec<TurnDelivery> {
        match self.st().get("deliveries") {
            Some(Value::Array(list)) => list
                .iter()
                .map(|d| TurnDelivery {
                    id: text(d, "id").unwrap(),
                    message_id: text(d, "messageId").unwrap(),
                    from_user: d["user"] == json!(true),
                })
                .collect(),
            _ => vec![TurnDelivery {
                id: "d1".into(),
                message_id: "m1".into(),
                from_user: true,
            }],
        }
    }

    fn sender(&self) -> Option<String> {
        match self.st().get("sender") {
            None => Some("agent-1".into()),
            Some(Value::Null) => None,
            Some(v) => v.as_str().map(str::to_string),
        }
    }
}

impl BrowserToolsHost for Fake {
    fn browser_allowed(&self) -> bool {
        !self.flag("browserOff")
    }
    fn agent_for_thread(&self, thread_id: &str) -> Option<String> {
        if thread_id == "thread-1" {
            self.sender()
        } else {
            None
        }
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> String {
        text(self.st(), "publicThread").unwrap_or_else(|| thread_id.to_string())
    }
    fn known_agent(&self, agent_id: &str) -> Option<KnownAgent> {
        (agent_id == "agent-1" && self.st()["knownAgent"] != json!(false)).then(|| KnownAgent {
            name: "Ada".into(),
            workspace_path: self.workspace_path(),
        })
    }
    fn is_execution_thread(&self, _thread_id: &str) -> bool {
        self.flag("executionThread")
    }
    fn is_person_thread(&self, _agent_id: &str, _thread_id: &str) -> bool {
        self.st()["personThread"] != json!(false)
    }
    fn messaging_link_for_thread(&self, _thread_id: &str) -> bool {
        self.flag("messagingLink")
    }
    fn channel_for_thread(&self, _thread_id: &str) -> Option<String> {
        text(self.st(), "channel")
    }
    fn channel_browser(&self, _channel_id: &str) -> Option<ChannelBrowser> {
        if self.st()["channelExists"] == json!(false) {
            return None;
        }
        Some(match self.st().get("channelBrowser") {
            None => ChannelBrowser::Members,
            Some(browser) => match browser["kind"].as_str() {
                Some("members") => ChannelBrowser::Members,
                Some("member") => ChannelBrowser::Member(text(browser, "agentId").unwrap()),
                _ => ChannelBrowser::None,
            },
        })
    }
    fn channel_agent_name(&self, agent_id: &str) -> Option<String> {
        self.st()["channelAgents"]
            .as_array()?
            .iter()
            .find(|a| a["id"] == json!(agent_id))
            .and_then(|a| text(a, "name"))
    }
    fn remote_person(&self, member_id: &str) -> bool {
        self.st()["remotePeople"]
            .as_array()
            .is_some_and(|p| p.contains(&json!(member_id)))
    }
    fn deliveries_by_turn(&self, _agent_id: &str, _turn_id: &str) -> Vec<TurnDelivery> {
        self.deliveries()
    }
    fn sender_member(&self, message_id: &str) -> Option<String> {
        text(&self.st()["members"], message_id)
    }
    fn delivery_from_chrome(&self, delivery_id: &str) -> bool {
        self.st()["chromeDeliveries"]
            .as_array()
            .is_some_and(|d| d.contains(&json!(delivery_id)))
    }
    fn has_vault_items(&self) -> bool {
        self.st()["vault"] != json!(false)
    }
    fn reload_vault<'a>(&'a self) -> BoxFuture<'a, Result<(), ToolError>> {
        self.log("reloadVault", None);
        ready(match text(self.st(), "reloadFails") {
            Some(message) => Err(ToolError::failed(message)),
            None => Ok(()),
        })
    }
}

impl BrowserHostPort for Fake {
    fn user_control_tab_for(&self, params: &Value) -> Option<String> {
        self.log("userControlTabFor", Some(params.clone()));
        text(self.st(), "held")
    }
    fn await_user_control_release<'a>(
        &'a self,
        tab_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ToolError>> {
        self.log("awaitUserControlRelease", Some(json!(tab_id)));
        Box::pin(async move { self.answer("release", Value::Null).await.map(|_| ()) })
    }
    fn handle_dynamic_tool<'a>(
        &'a self,
        params: &'a Value,
        hooks: DynamicToolHooks,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        self.log(
            "handleDynamicTool",
            Some(json!({ "params": params, "cardVault": hooks.card_vault.is_some() })),
        );
        Box::pin(async move {
            if let Some(tab) = text(self.st(), "hostUserControl") {
                return hooks.on_user_control.run(&tab).await;
            }
            let tool = params["tool"].as_str().unwrap_or_default();
            self.answer("host", ok(&format!("host {tool}"))).await
        })
    }
    fn end_control(&self, thread_id: &str, turn_id: &str) {
        self.log(
            "endControl",
            Some(json!({ "threadId": thread_id, "turnId": turn_id })),
        );
    }
    fn upload_files<'a>(
        &'a self,
        agent_id: &'a str,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        self.log(
            "uploadFiles",
            Some(json!({ "agentId": agent_id, "params": params })),
        );
        self.answer("uploads", ok("uploaded"))
    }
}

struct NoCards;
impl CardVault for NoCards {
    fn secret(&self, _card_id: &str) -> Option<Value> {
        None
    }
    fn approved(&self, _card_id: &str, _page: &str, _frames: &[String]) -> bool {
        false
    }
    fn approve<'a>(
        &'a self,
        _card_id: &'a str,
        _page: &'a str,
        _frames: &'a [String],
    ) -> BoxFuture<'a, Result<bool, ToolError>> {
        ready(Ok(false))
    }
}

impl BrowserAttention for Fake {
    fn browser_takeover_blocks(
        &self,
        agent_id: &str,
        thread_id: &str,
        tab_id: Option<&str>,
    ) -> bool {
        let mut entry = json!({ "agentId": agent_id, "threadId": thread_id });
        if let Some(tab) = tab_id {
            entry["tabId"] = json!(tab);
        }
        self.log("takeoverBlocks", Some(entry));
        self.flag("blocks")
    }
    fn surface_browser_takeover<'a>(
        &'a self,
        _client: &'a str,
        request: &'a Value,
    ) -> BoxFuture<'a, Value> {
        self.log("surfaceTakeover", Some(request.clone()));
        Box::pin(async move { self.answer("takeover", ok("takeover done")).await.unwrap() })
    }
    fn request_vault_item<'a>(
        &'a self,
        _client: &'a str,
        request: &'a Value,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Option<Value>, ToolError>> {
        self.log(
            "requestVaultItem",
            Some(json!({ "request": request, "params": params })),
        );
        Box::pin(async move {
            let value = self.answer("vaultItem", ok("vault item")).await?;
            Ok((!value.is_null()).then_some(value))
        })
    }
    fn list_vault_logins<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        self.log("listVaultLogins", Some(params.clone()));
        self.answer("vaultOp", ok("logins"))
    }
    fn list_vault_items<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        self.log("listVaultItems", Some(params.clone()));
        self.answer("vaultOp", ok("items"))
    }
    fn save_vault_item<'a>(
        &'a self,
        params: &'a Value,
        requested_by_person: RequestedByPerson<'a>,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        self.log(
            "saveVaultItem",
            Some(json!({ "params": params, "requestedByPerson": requested_by_person() })),
        );
        self.answer("vaultOp", ok("saved"))
    }
    fn delete_vault_item<'a>(
        &'a self,
        _client: &'a str,
        _request: &'a Value,
        _cancel: &'a CancellationToken,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        self.log("deleteVaultItem", Some(params.clone()));
        self.answer("vaultOp", ok("deleted"))
    }
    fn card_vault(
        &self,
        _client: &str,
        request: &Value,
        params: &Value,
        _cancel: &CancellationToken,
    ) -> Option<Arc<dyn CardVault>> {
        self.log(
            "cardVault",
            Some(json!({ "request": request, "params": params })),
        );
        self.flag("cardVault")
            .then(|| Arc::new(NoCards) as Arc<dyn CardVault>)
    }
}

impl ClientBrowser for Fake {
    fn tabs(&self, member_id: &str) -> Option<Vec<SharedChrome>> {
        let chromes = self.st()["chromes"].get(member_id)?.as_array()?;
        Some(
            chromes
                .iter()
                .map(|c| SharedChrome {
                    chrome: text(c, "chrome").unwrap(),
                    tabs: c["tabs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t.as_object().unwrap().clone())
                        .collect(),
                })
                .collect(),
        )
    }
    fn call<'a>(
        &'a self,
        member_id: &'a str,
        chrome: &'a str,
        agent: &'a ClientAgent,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<ClientBrowserResult, ClientBrowserFailed>> {
        self.log(
            "clientCall",
            Some(json!({ "memberId": member_id, "chrome": chrome, "agent": { "id": agent.id, "name": agent.name }, "command": command })),
        );
        let next = self
            .0
            .client_answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(json!({ "result": {} }));
        Box::pin(async move {
            if next == json!("hang") {
                self.0.waiting.notify_one();
                std::future::pending::<()>().await;
            }
            if let Some(failure) = next.get("fail") {
                return Err(ClientBrowserFailed {
                    code: ClientFailureCode::parse(failure["code"].as_str().unwrap()).unwrap(),
                    message: text(failure, "message").unwrap_or_default(),
                });
            }
            let result = &next["result"];
            Ok(ClientBrowserResult {
                tab: result.get("tab").and_then(Value::as_object).cloned(),
                text: text(result, "text"),
                image: text(result, "image"),
            })
        })
    }
}

// ---------------------------------------------------------------- suggest_marketplace_app

fn config_of(value: &Value) -> McpServerConfig {
    McpServerConfig::from_json(value).expect("MCP server config")
}

impl MarketplaceHost for Fake {
    fn github_connected(&self) -> bool {
        self.flag("githubConnected")
    }
    fn password_manager_connected(&self, manager: &str) -> bool {
        self.st()["passwordManagers"]
            .as_array()
            .is_some_and(|m| m.contains(&json!(manager)))
    }
    fn messaging_connections(&self) -> Vec<MessagingConnection> {
        self.st()["connections"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| MessagingConnection {
                connection_id: text(c, "connectionId").unwrap(),
                platform: text(c, "platform").unwrap(),
                enabled: c["enabled"] == json!(true),
                last_error_code: text(c, "lastErrorCode"),
                orchestrator_agent_id: text(c, "orchestratorAgentId"),
            })
            .collect()
    }
    fn messaging_keys_unreadable(&self, connection_id: &str) -> bool {
        self.st()["unreadable"]
            .as_array()
            .is_some_and(|u| u.contains(&json!(connection_id)))
    }
    fn agent_ids(&self) -> Vec<String> {
        match self.st()["agentIds"].as_array() {
            Some(ids) => ids
                .iter()
                .map(|id| id.as_str().unwrap().to_string())
                .collect(),
            None => vec!["agent-1".into()],
        }
    }
    fn marketplace_app_server(&self, app_id: &str) -> Option<MarketplaceAppServer> {
        self.log("marketplaceAppServer", Some(json!(app_id)));
        let installed = self.st()["installed"].get(app_id)?;
        Some(MarketplaceAppServer {
            config: config_of(&installed["config"]),
            setup_steps: installed["setupSteps"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect(),
        })
    }
    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        BrowserToolsHost::public_thread_id(self, agent_id, thread_id)
    }
    fn turn_delivery_count(&self, _agent_id: &str, _turn_id: &str) -> usize {
        self.deliveries().len()
    }
    fn open_teammate_request_count(&self, _agent_id: &str, _turn_id: &str) -> usize {
        self.st()["openTeammate"].as_u64().unwrap_or(0) as usize
    }
    fn channel_for_thread(&self, thread_id: &str) -> Option<String> {
        BrowserToolsHost::channel_for_thread(self, thread_id)
    }
    fn post_system_card(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        card: SystemCard,
    ) -> Result<(), ToolError> {
        self.log(
            "card",
            Some(json!({
                "agentId": agent_id,
                "threadId": thread_id,
                "turnId": turn_id,
                "itemType": card.item_type,
                "text": card.text,
                "eventType": card.event_type,
                "detail": card.detail,
            })),
        );
        match text(self.st(), "cardFails") {
            Some(message) => Err(ToolError::failed(message)),
            None => Ok(()),
        }
    }
}

impl NetRouterHost for Fake {
    fn agent_for_thread(&self, thread_id: &str) -> Option<String> {
        BrowserToolsHost::agent_for_thread(self, thread_id)
    }
    fn gate(&self) -> Gate {
        Gate::from_json(&self.st()["$gate"])
    }
    fn redact_mcp(&self, text: &str) -> String {
        text.to_string()
    }
    fn remember_tool_failure(&self, _thread_id: &str, _tool: &str, _answer: &Value) {}
}

fn scrub(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("mcp-secret-") {
        out.push_str(&rest[..at]);
        let digits = rest[at + 11..]
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if digits == 0 {
            out.push_str("mcp-secret-");
            rest = &rest[at + 11..];
        } else {
            out.push_str("[mcp]");
            rest = &rest[at + 11 + digits..];
        }
    }
    out.push_str(rest);
    out
}

/// Only what `marketplaceAppStatus` reaches; anything else would be a wrong path.
impl McpHost for Fake {
    fn has_servers(&self) -> bool {
        self.st().get("mcp").is_some()
    }
    fn list(&self) -> Vec<McpServerConfig> {
        self.st()["mcp"]["list"]
            .as_array()
            .into_iter()
            .flatten()
            .map(config_of)
            .collect()
    }
    fn built_in(&self) -> Vec<McpServerConfig> {
        unreachable!("built_in")
    }
    fn sign_ins(&self) -> Vec<McpSignInState> {
        self.st()["mcp"]["signIns"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| McpSignInState {
                mcp_server_id: text(v, "mcpServerId").unwrap(),
                signed_in: v["signedIn"] == json!(true),
                needs_sign_in: v.get("needsSignIn").and_then(Value::as_bool),
            })
            .collect()
    }
    fn sign_in_failure(&self, config: &McpServerConfig) -> Option<String> {
        text(&self.st()["mcp"]["signInFailures"], &config.id)
    }
    fn save<'a>(&'a self, _config: &'a McpServerConfig) -> BoxFuture<'a, Result<(), ToolError>> {
        unreachable!("save")
    }
    fn set_enabled<'a>(
        &'a self,
        _id: &'a str,
        _enabled: bool,
    ) -> BoxFuture<'a, Result<(), ToolError>> {
        unreachable!("set_enabled")
    }
    fn remove<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<(), ToolError>> {
        unreachable!("remove")
    }
    fn inspect<'a>(
        &'a self,
        config: &'a McpServerConfig,
        tested: bool,
    ) -> BoxFuture<'a, Result<McpProbeOutcome, ToolError>> {
        self.log(
            "mcp.inspect",
            Some(json!({ "id": config.id, "tested": tested })),
        );
        let outcome = self.st()["mcp"]
            .get("inspect")
            .cloned()
            .unwrap_or(json!({ "toolCount": 1, "error": null, "tools": ["t"], "needs": null }));
        ready(match text(&outcome, "fail") {
            Some(message) => Err(ToolError::failed(message)),
            None => Ok(McpProbeOutcome::from_json(&outcome).unwrap()),
        })
    }
    fn sign_in_offer<'a>(&'a self, _config: &'a McpServerConfig) -> BoxFuture<'a, SignInOffer> {
        unreachable!("sign_in_offer")
    }
    fn redact(&self, text: &str) -> String {
        scrub(text)
    }
    fn for_agent(&self, _agent_id: &str) -> Vec<McpServerConfig> {
        unreachable!("for_agent")
    }
    fn allows_agent(&self, _id: &str, _agent_id: &str) -> bool {
        unreachable!("allows_agent")
    }
    fn call_tool<'a>(
        &'a self,
        _config: &'a McpServerConfig,
        _name: &'a str,
        _arguments: &'a Value,
    ) -> BoxFuture<'a, Result<McpCallAnswer, ToolError>> {
        unreachable!("call_tool")
    }
    fn computer_use_enabled(&self, _agent_id: &str) -> bool {
        unreachable!("computer_use_enabled")
    }
    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        BrowserToolsHost::public_thread_id(self, agent_id, thread_id)
    }
    fn await_tool_approval<'a>(
        &'a self,
        _approval: Approval,
        _options: ApprovalOptions,
    ) -> BoxFuture<'a, Result<Decision, ToolError>> {
        unreachable!("await_tool_approval")
    }
    fn requested_by_person(&self, _agent_id: &str, _turn_id: &str, _thread_id: &str) -> bool {
        unreachable!("requested_by_person")
    }
    fn messaging_link_for_thread(&self, _thread_id: &str) -> bool {
        unreachable!("messaging_link_for_thread")
    }
    fn channel_for_thread(&self, _thread_id: &str) -> Option<String> {
        unreachable!("channel_for_thread")
    }
    fn local_request_holds<'a>(
        &'a self,
        _c: &'a str,
        _a: &'a str,
        _t: &'a str,
        _token: &'a str,
    ) -> BoxFuture<'a, bool> {
        unreachable!("local_request_holds")
    }
    fn turn_has_card(
        &self,
        _agent_id: &str,
        _thread_id: &str,
        turn_id: &str,
        item_type: &str,
    ) -> bool {
        self.st()["snapshotMessages"].as_array().is_some_and(|m| {
            m.iter()
                .any(|m| m["turnId"] == json!(turn_id) && m["itemType"] == json!(item_type))
        })
    }
    fn post_system_card(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        card: SystemCard,
    ) -> Result<(), ToolError> {
        MarketplaceHost::post_system_card(self, agent_id, thread_id, turn_id, card)
    }
    fn record_mcp_server_adder<'a>(
        &'a self,
        _agent_id: &'a str,
        _turn_id: &'a str,
        _config: &'a McpServerConfig,
    ) -> BoxFuture<'a, ()> {
        unreachable!("record_mcp_server_adder")
    }
    fn mcp_server_owners_removed<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, ()> {
        unreachable!("mcp_server_owners_removed")
    }
    fn register_secret_values(&self, _values: &[String]) {
        unreachable!("register_secret_values")
    }
    fn redact_text(&self, _text: &str) -> String {
        unreachable!("redact_text")
    }
    fn env_var(&self, _name: &str) -> Option<String> {
        unreachable!("env_var")
    }
    fn relays_mcp_server(&self, _thread_id: &str, _config: &McpServerConfig) -> Option<bool> {
        unreachable!("relays_mcp_server")
    }
    fn call_relayed_mcp_tool<'a>(
        &'a self,
        _t: &'a str,
        _c: &'a McpServerConfig,
        _tool: &'a str,
        _a: &'a Value,
    ) -> BoxFuture<'a, Result<Option<McpCallAnswer>, ToolError>> {
        unreachable!("call_relayed_mcp_tool")
    }
}

// ---------------------------------------------------------------- the replay

fn response(outcome: NetOutcome) -> Value {
    match outcome {
        NetOutcome::Answer(result) => json!({ "result": result }),
        NetOutcome::Error(message) => json!({ "error": { "code": -32603, "message": message } }),
        NetOutcome::Cancelled => json!({ "none": true }),
        NetOutcome::NotHandled => panic!("the router did not take the call"),
    }
}

fn request_of(namespace: &str, tool: &str, arguments: &Value) -> Value {
    json!({
        "id": 7,
        "method": "item/tool/call",
        "params": {
            "threadId": "thread-1",
            "turnId": "turn-1",
            "callId": "call-1",
            "namespace": namespace,
            "tool": tool,
            "arguments": arguments,
        },
    })
}

/// The recorder's normalization: the primer text, the workspace folder and the screenshot file names.
fn normalize(value: &Value, workspace: &Path, primer: &str) -> Value {
    let text = serde_json::to_string(value).unwrap();
    let text = text.replace(&serde_json::to_string(primer).unwrap(), "\"<primer>\"");
    let text = text.replace(&workspace.to_string_lossy().into_owned(), "<workspace>");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("screenshot-") {
        out.push_str(&rest[..at]);
        let candidate = &rest[at + 11..];
        // `\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-\d{3}Z-[0-9a-f]{8}\.(png|jpg)`
        let shape = candidate.len() >= 37
            && candidate.as_bytes()[..24]
                .iter()
                .enumerate()
                .all(|(i, b)| match i {
                    4 | 7 | 13 | 16 | 19 => *b == b'-',
                    10 => *b == b'T',
                    23 => *b == b'Z',
                    _ => b.is_ascii_digit(),
                })
            && candidate.as_bytes()[24] == b'-'
            && candidate.as_bytes()[25..33]
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
            && candidate.as_bytes()[33] == b'.';
        let extension = if shape {
            [".png", ".jpg"]
                .into_iter()
                .find(|e| candidate[33..].starts_with(e))
        } else {
            None
        };
        match (shape, extension) {
            (true, Some(extension)) => {
                out.push_str(&format!("screenshot-<time>-<id>{extension}"));
                rest = &candidate[37..];
            }
            _ => {
                out.push_str("screenshot-");
                rest = candidate;
            }
        }
    }
    out.push_str(rest);
    serde_json::from_str(&out).unwrap()
}

fn files_of(workspace: &Path) -> Value {
    let folder = workspace.join("browser-screenshots");
    let Ok(meta) = std::fs::metadata(&folder) else {
        return json!([]);
    };
    if !meta.is_dir() {
        return json!([]);
    }
    #[cfg(unix)]
    let mode = |path: &Path| {
        std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(path).unwrap().permissions())
            & 0o777
    };
    #[cfg(not(unix))]
    let mode = |_: &Path| 0u32;
    let mut files = vec![json!({ "folderMode": mode(&folder) })];
    for entry in std::fs::read_dir(&folder).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        files.push(json!({
            "name": path.file_name().unwrap().to_string_lossy(),
            "base64": base64_encode(&bytes),
            "mode": mode(&path),
        }));
    }
    Value::Array(files)
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

async fn replay(scenario: &Value, primer: &str) -> Result<(), String> {
    let name = scenario["name"].as_str().unwrap();
    let workspace = std::env::temp_dir().join(format!(
        "cb-browser-tools-rs-{}-{}",
        std::process::id(),
        name.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>()
    ));
    let _ = std::fs::remove_dir_all(&workspace);
    std::fs::create_dir_all(&workspace).unwrap();
    let mut state = scenario["state"].clone();
    state["$gate"] = scenario["gate"].clone();
    if state["workspaceBlocked"] == json!(true) {
        std::fs::write(workspace.join("browser-screenshots"), "not a folder").unwrap();
    }
    let cancel = CancellationToken::new();
    let core = Arc::new(Core {
        client_answers: Mutex::new(
            state["clientAnswers"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into(),
        ),
        state,
        workspace: workspace.clone(),
        effects: Mutex::new(Vec::new()),
        cancel: cancel.clone(),
        waiting: Notify::new(),
    });
    let fake = Fake(core.clone());
    let namespace = scenario["namespace"].as_str().unwrap().to_string();
    let browser_router = Arc::new(BrowserRouter::new(
        Arc::new(fake.clone()),
        Arc::new(fake.clone()),
        Arc::new(fake.clone()),
        (fake.st()["clientBrowser"] != json!(false))
            .then(|| Arc::new(fake.clone()) as Arc<dyn ClientBrowser>),
        BrowserPrimer::default(),
    ));
    let mcp = fake
        .st()
        .get("mcp")
        .map(|_| Arc::new(McpTools::new(Arc::new(fake.clone()))));
    let net_router = Arc::new(NetRouter::new(
        Arc::new(fake.clone()),
        vec![Arc::new(MarketplaceTools::new(Arc::new(fake.clone()), mcp))],
    ));
    let mut calls = vec![(
        scenario["tool"].as_str().unwrap().to_string(),
        scenario["arguments"].clone(),
    )];
    for next in scenario["then"].as_array().unwrap() {
        calls.push((
            next["tool"].as_str().unwrap().to_string(),
            next["arguments"].clone(),
        ));
    }
    let abort = scenario["abort"].as_str().map(str::to_string);
    let mut responses = Vec::new();
    for (index, (tool, arguments)) in calls.into_iter().enumerate() {
        let request = request_of(&namespace, &tool, &arguments);
        if index == 0 && abort.as_deref() == Some("before") {
            cancel.cancel();
        }
        let run = {
            let (browser_router, net_router, cancel, namespace) = (
                browser_router.clone(),
                net_router.clone(),
                cancel.clone(),
                namespace.clone(),
            );
            tokio::spawn(async move {
                if namespace == "codebot" {
                    let call = ToolCall::new(
                        "thread-1",
                        "turn-1",
                        "call-1",
                        &tool,
                        request["params"]["arguments"].clone(),
                    );
                    let mut call = call;
                    call.namespace = Some("codebot".into());
                    net_router.call(&call, &cancel).await
                } else {
                    browser_router.call("client-1", &request, &cancel).await
                }
            })
        };
        if index == 0 && abort.as_deref() == Some("during") {
            tokio::time::timeout(std::time::Duration::from_secs(5), core.waiting.notified())
                .await
                .map_err(|_| format!("{name}: no fake waited"))?;
            fake.log("abort", None);
            fake.log(
                "cancelRequest",
                Some(json!({ "id": 7, "providerStoppedWaiting": false })),
            );
            cancel.cancel();
        }
        responses.push(response(run.await.unwrap()));
    }
    let effects = Value::Array(core.effects.lock().unwrap().clone());
    let files = files_of(&workspace);
    let got = normalize(
        &json!({ "responses": responses, "effects": effects, "files": files }),
        &workspace,
        primer,
    );
    let _ = std::fs::remove_dir_all(&workspace);
    let mut got_files = got["files"].as_array().cloned().unwrap_or_default();
    // File names are normalized; their order in a folder is not fixed (there is one file at most).
    got_files.sort_by_key(|f| f.to_string());
    let mut want_files = scenario["files"].as_array().cloned().unwrap_or_default();
    want_files.sort_by_key(|f| f.to_string());
    let checks = [
        (
            "responses",
            got["responses"].clone(),
            scenario["responses"].clone(),
        ),
        (
            "effects",
            got["effects"].clone(),
            scenario["effects"].clone(),
        ),
        ("files", Value::Array(got_files), Value::Array(want_files)),
    ];
    for (part, got, want) in checks {
        let (got, want) = (
            serde_json::to_string(&got).unwrap(),
            serde_json::to_string(&want).unwrap(),
        );
        if got != want {
            return Err(format!(
                "{name}: {part}\n  want {}\n  got  {}",
                &want[..want.len().min(1500)],
                &got[..got.len().min(1500)]
            ));
        }
    }
    Ok(())
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn router_scenarios_match_the_typescript() {
    let fixture = fixture();
    let primer = fixture["primer"].as_str().unwrap();
    assert_eq!(
        primer,
        serde_json::to_string(&json!({ "browserTools": browser_tools_primer() })).unwrap(),
        "the browser tools primer differs"
    );
    let scenarios = fixture["scenarios"].as_array().unwrap();
    assert!(scenarios.len() > 150, "{} scenarios", scenarios.len());
    let mut failures = Vec::new();
    for scenario in scenarios {
        if let Err(failure) = replay(scenario, primer).await {
            failures.push(failure);
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} scenarios differ:\n{}",
        failures.len(),
        scenarios.len(),
        failures.join("\n")
    );
}

#[test]
fn the_primer_is_given_once_per_thread() {
    let primer = BrowserPrimer::default();
    primer.mark("thread-2");
    let plain = ok("x");
    assert_eq!(primer.with_primer("thread-2", plain.clone()), plain);
    let first = primer.with_primer("thread-1", plain.clone());
    assert_eq!(first["contentItems"].as_array().unwrap().len(), 2);
    assert_eq!(primer.with_primer("thread-1", plain.clone()), plain);
}
