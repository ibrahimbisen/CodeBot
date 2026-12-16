//! The network tools (src/tools/net) against the TypeScript: `tests/fixtures/net-tools.json` is recorded by
//! `tools/record-net-tools.ts` from the real `CodeBotToolRouter.handle`, `messaging-tools.ts` and `contracts/feedback.ts`.
//! Each router scenario runs here on fakes built from the same state; the answer and the logged side effects must be
//! the same.

use codebot_runtime::redaction::Redactor;
use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::ToolCall;
use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::feedback::{
    self, AgentFeedback, BugDetails, FeatureDetails, Feedback, FeedbackFacts, FeedbackHost,
    FeedbackPhone, FeedbackTools, PhoneAnswer, ReportAgent, SendResult, SimilarIssue, ToolFailures,
    WithdrawResult,
};
use codebot_runtime::tools::net::mcp::{
    McpCallAnswer, McpHost, McpProbeOutcome, McpServerConfig, McpSignInState, McpTools,
    SignInOffer, SystemCard,
};
use codebot_runtime::tools::net::messaging::{
    self, ConnectionRecord, HistoryFilter, InboundCall, MessagingHost, MessagingLink,
    MessagingTools, OutboundCall, PingInput,
};
use codebot_runtime::tools::net::web::{VideoReading, WebHost, WebTools};
use codebot_runtime::tools::net::{
    Approval, ApprovalOptions, BoxFuture, Decision, NetHandler, NetOutcome, NetRouter,
    NetRouterHost,
};
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use tokio_util::sync::CancellationToken;

fn fixture() -> &'static Value {
    static DATA: OnceLock<Value> = OnceLock::new();
    DATA.get_or_init(|| {
        serde_json::from_str(include_str!("fixtures/net-tools.json")).expect("net-tools fixture")
    })
}

const NOW: f64 = 1_780_315_200_000.0; // 2026-06-01T12:00:00.000Z

fn scrub(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("mcp-secret-") {
        let after = &rest[at + "mcp-secret-".len()..];
        let digits = after.bytes().take_while(u8::is_ascii_digit).count();
        out.push_str(&rest[..at]);
        if digits == 0 {
            out.push_str("mcp-secret-");
        } else {
            out.push_str("[mcp]");
        }
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

fn s(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_string)
}

// ---------------------------------------------------------------- the fakes

struct Core {
    state: Value,
    gate: Gate,
    fx: Mutex<Vec<Value>>,
    approvals: Mutex<VecDeque<String>>,
    servers: Mutex<Vec<Value>>,
    created: Mutex<u32>,
    failures: ToolFailures,
    redactor: Arc<Mutex<Redactor>>,
}

impl Core {
    fn log(&self, name: &str, value: Value) {
        self.fx.lock().unwrap().push(json!([name, value]));
    }
    fn m(&self) -> &Value {
        self.state.get("messaging").unwrap_or(&Value::Null)
    }
    fn f(&self) -> &Value {
        self.state.get("feedback").unwrap_or(&Value::Null)
    }
    fn x(&self) -> &Value {
        self.state.get("mcp").unwrap_or(&Value::Null)
    }
    fn requested(&self) -> bool {
        self.state.get("requestedByPerson") != Some(&Value::Bool(false))
    }
}

#[derive(Clone)]
struct Fake(Arc<Core>);

struct FakeFeedback(Arc<Core>);

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    Box::pin(async move { value })
}

impl NetRouterHost for Fake {
    fn agent_for_thread(&self, thread_id: &str) -> Option<String> {
        if thread_id != "thread-1" {
            return None;
        }
        match self.0.state.get("sender") {
            None => Some("agent-1".into()),
            Some(Value::Null) => None,
            Some(v) => v.as_str().map(str::to_string),
        }
    }
    fn gate(&self) -> Gate {
        self.0.gate.clone()
    }
    fn redact_mcp(&self, text: &str) -> String {
        scrub(text)
    }
    fn remember_tool_failure(&self, thread_id: &str, tool: &str, answer: &Value) {
        self.0.failures.remember(thread_id, tool, answer, NOW);
    }
}

impl Fake {
    fn approve(&self, approval: Approval, options: ApprovalOptions) -> Result<Decision, ToolError> {
        self.0.log(
            "approval",
            json!({ "approval": approval.to_json(), "options": { "alwaysAsk": options.always_ask, "ownerOnly": options.owner_only } }),
        );
        let decision = self
            .0
            .approvals
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "cancel".into());
        if decision == "fail" {
            return Err(ToolError::failed("The approval failed."));
        }
        Ok(Decision::parse(&decision).expect("decision"))
    }
    fn public_thread(&self, thread_id: &str) -> String {
        s(&self.0.state, "publicThread").unwrap_or_else(|| thread_id.to_string())
    }
    fn card(&self, agent_id: &str, thread_id: &str, turn_id: &str, card: SystemCard) {
        self.0.log(
            "card",
            json!({
                "agentId": agent_id, "threadId": thread_id, "turnId": turn_id, "itemType": card.item_type,
                "text": card.text, "eventType": card.event_type, "detail": card.detail,
            }),
        );
    }
    fn agent(&self) -> Value {
        let mut agent = json!({ "provider": "codex", "model": "gpt-5", "reasoningEffort": "high" });
        if let Some(Value::Object(more)) = self.0.state.get("agent") {
            for (k, v) in more {
                agent[k] = v.clone();
            }
        }
        agent
    }
}

impl WebHost for Fake {
    fn search_web<'a>(
        &'a self,
        _agent_id: &'a str,
        query: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        self.0.log("searchWeb", json!(query));
        let web = self.0.state.get("web").cloned().unwrap_or(Value::Null);
        ready(match s(&web, "searchFails") {
            Some(message) => Err(message),
            None => Ok(s(&web, "answer").unwrap_or_else(|| format!("results for {query}"))),
        })
    }
    fn has_video_reader(&self) -> bool {
        self.0.state.get("video").is_some()
    }
    fn read_video<'a>(
        &'a self,
        url: &'a str,
        frames: u32,
    ) -> BoxFuture<'a, Result<VideoReading, String>> {
        self.0
            .log("readVideo", json!({ "url": url, "frames": frames }));
        let video = &self.0.state["video"];
        ready(match s(video, "reason") {
            Some(reason) => Err(reason),
            None => Ok(VideoReading::from_json(&video["reading"]).expect("reading")),
        })
    }
    fn redact_mcp(&self, text: &str) -> String {
        scrub(text)
    }
}

impl AgentFeedback for FakeFeedback {
    fn signed_in(&self) -> bool {
        self.0.f().get("signedIn") != Some(&Value::Bool(false))
    }
    fn similar<'a>(&'a self, title: &'a str) -> BoxFuture<'a, Vec<SimilarIssue>> {
        self.0.log("similar", json!(title));
        let issues = self
            .0
            .f()
            .get("similar")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        ready(
            issues
                .iter()
                .map(|i| SimilarIssue {
                    number: i["number"].as_f64().unwrap(),
                    title: s(i, "title").unwrap(),
                    url: s(i, "url").unwrap(),
                    summary: s(i, "summary").unwrap(),
                })
                .collect(),
        )
    }
    fn send<'a>(&'a self, feedback: &'a Feedback) -> BoxFuture<'a, Result<SendResult, ToolError>> {
        self.0.log("send", feedback.to_json());
        let send = self.0.f().get("send").cloned().unwrap_or(Value::Null);
        ready(if let Some(message) = s(&send, "fail") {
            Err(ToolError::Failed(message))
        } else {
            Ok(match send.get("status").and_then(Value::as_str) {
                None => SendResult::Sent {
                    url: "https://github.com/ibrahimbisen/CodeBot/issues/12".into(),
                    number: 12.0,
                    comment: false,
                },
                Some("sent") => SendResult::Sent {
                    url: s(&send, "url").unwrap(),
                    number: send["number"].as_f64().unwrap(),
                    comment: send["comment"] == json!(true),
                },
                Some("signedOut") => SendResult::SignedOut,
                Some("limited") => SendResult::Limited {
                    daily: send["daily"] == json!(true),
                    retry_after_seconds: send["retryAfterSeconds"].as_f64(),
                },
                Some(other) => panic!("send status {other}"),
            })
        })
    }
    fn withdraw(&self, number: i64) -> BoxFuture<'_, Result<WithdrawResult, ToolError>> {
        self.0.log("withdraw", json!(number));
        let withdraw = self.0.f().get("withdraw").cloned().unwrap_or(Value::Null);
        ready(if let Some(message) = s(&withdraw, "fail") {
            Err(ToolError::Failed(message))
        } else {
            Ok(
                match withdraw
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("withdrawn")
                {
                    "withdrawn" => WithdrawResult::Withdrawn,
                    "signedOut" => WithdrawResult::SignedOut,
                    "notYours" => WithdrawResult::NotYours,
                    "unavailable" => WithdrawResult::Unavailable,
                    "moved" => WithdrawResult::Moved,
                    "limited" => WithdrawResult::Limited {
                        retry_after_seconds: withdraw["retryAfterSeconds"].as_f64(),
                    },
                    other => panic!("withdraw status {other}"),
                },
            )
        })
    }
}

fn facts_from(v: &Value) -> FeedbackFacts {
    FeedbackFacts {
        platform: s(v, "platform").unwrap(),
        version: s(v, "version"),
        os: s(v, "os"),
        built_from_source: v.get("builtFromSource") == Some(&json!(true)),
        host: s(v, "host"),
    }
}

impl FeedbackHost for Fake {
    fn feedback(&self) -> Option<Arc<dyn AgentFeedback>> {
        (self.0.f().get("service") == Some(&json!(true)))
            .then(|| Arc::new(FakeFeedback(self.0.clone())) as Arc<dyn AgentFeedback>)
    }
    fn has_withdrawal(&self) -> bool {
        self.0.f().get("withdrawal") != Some(&json!(false))
    }
    fn feedback_facts(&self) -> Option<FeedbackFacts> {
        self.0
            .f()
            .get("facts")
            .filter(|f| !f.is_null())
            .map(facts_from)
    }
    fn require_agent(&self, _agent_id: &str) -> Result<ReportAgent, String> {
        let agent = self.agent();
        Ok(ReportAgent {
            provider: s(&agent, "provider").unwrap(),
            model: s(&agent, "model").unwrap(),
            effort: s(&agent, "reasoningEffort").unwrap(),
        })
    }
    fn provider_version(&self, _provider: &str) -> Option<String> {
        s(&self.0.state, "providerVersion")
    }
    fn snapshot_messages(&self, _agent_id: &str, _turn_id: &str) -> Vec<Value> {
        self.0
            .state
            .get("snapshotMessages")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }
    fn tool_failures(&self) -> &ToolFailures {
        &self.0.failures
    }
    fn now_ms(&self) -> f64 {
        NOW
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> String {
        self.public_thread(thread_id)
    }
    fn requested_by_person(&self, _agent_id: &str, _turn_id: &str, _thread_id: &str) -> bool {
        self.0.requested()
    }
    fn await_tool_approval(
        &self,
        approval: Approval,
        options: ApprovalOptions,
    ) -> BoxFuture<'_, Result<Decision, ToolError>> {
        ready(self.approve(approval, options))
    }
    fn await_phone_feedback_approval(
        &self,
        approval: Approval,
    ) -> BoxFuture<'_, Result<PhoneAnswer, ToolError>> {
        self.0.log("phoneApproval", approval.to_json());
        let answer = self
            .0
            .state
            .get("phoneAnswer")
            .cloned()
            .unwrap_or(json!({ "decision": "cancel" }));
        ready(Ok(PhoneAnswer {
            decision: Decision::parse(answer["decision"].as_str().unwrap()).unwrap(),
            phone: answer.get("phone").and_then(FeedbackPhone::parse),
        }))
    }
    fn post_feedback_card(
        &self,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        item_type: &str,
        text: &str,
    ) -> Result<(), ToolError> {
        self.card(
            agent_id,
            thread_id,
            turn_id,
            SystemCard {
                item_type: item_type.into(),
                text: text.into(),
                event_type: "feedback.sent".into(),
                detail: json!({}),
            },
        );
        Ok(())
    }
    fn mark_feedback_withdrawn(&self, agent_id: &str, thread_id: &str, number: i64) {
        self.0.log(
            "markWithdrawn",
            json!({ "agentId": agent_id, "threadId": thread_id, "number": number }),
        );
    }
    fn redact_mcp(&self, text: &str) -> String {
        scrub(text)
    }
    fn redact_text(&self, text: &str) -> String {
        self.0.redactor.lock().unwrap().redact_text(text)
    }
    fn mask_identifiers(&self, text: &str) -> String {
        text.to_string()
    }
}

impl MessagingHost for Fake {
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> String {
        self.public_thread(thread_id)
    }
    fn link_for_thread(&self, _thread_id: &str) -> Option<MessagingLink> {
        let link = self.0.m().get("link")?;
        Some(MessagingLink {
            link_id: s(link, "linkId").unwrap_or_else(|| "link-1".into()),
            agent_id: s(link, "agentId").unwrap_or_else(|| "agent-1".into()),
            connection_id: s(link, "connectionId").unwrap_or_else(|| "c1".into()),
            is_direct: link.get("isDirect") == Some(&json!(true)),
        })
    }
    fn turn_serves_external_chat(&self, _agent_id: &str, _turn_id: &str) -> bool {
        self.0.m().get("servesExternal") == Some(&json!(true))
    }
    fn connections(&self) -> Vec<ConnectionRecord> {
        self.0
            .m()
            .get("connections")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|c| ConnectionRecord {
                connection_id: s(c, "connectionId").unwrap(),
                platform: s(c, "platform").unwrap(),
                workspace_name: s(c, "workspaceName").unwrap(),
                enabled: c["enabled"] == json!(true),
            })
            .collect()
    }
    fn has_outbound(&self) -> bool {
        self.0.m().get("outbound") != Some(&json!(false))
    }
    fn outbound_places<'a>(&'a self, connection_id: &'a str) -> BoxFuture<'a, Value> {
        self.0.log("places", json!(connection_id));
        ready(
            self.0
                .m()
                .get("places")
                .cloned()
                .unwrap_or(json!({ "places": [{ "id": "C1", "name": "general" }] })),
        )
    }
    fn outbound_history<'a>(
        &'a self,
        connection_id: &'a str,
        place_id: &'a str,
        limit: u64,
        filter: &'a HistoryFilter,
    ) -> BoxFuture<'a, Value> {
        self.0.log(
            "outboundHistory",
            json!({ "connectionId": connection_id, "placeId": place_id, "limit": limit, "filter": filter.to_json() }),
        );
        ready(
            self.0
                .m()
                .get("history")
                .cloned()
                .unwrap_or(json!({ "error": "no history" })),
        )
    }
    fn outbound_post<'a>(
        &'a self,
        connection_id: &'a str,
        place_id: &'a str,
        reply_to: Option<&'a str>,
        markdown: &'a str,
        files: Vec<Value>,
        embeds: &'a [Value],
    ) -> BoxFuture<'a, Value> {
        self.0.log(
            "post",
            json!({ "connectionId": connection_id, "place": place_id, "replyTo": reply_to, "markdown": markdown, "files": files, "embeds": embeds }),
        );
        ready(
            self.0
                .m()
                .get("post")
                .cloned()
                .unwrap_or(json!({ "posted": true, "messageId": "M1" })),
        )
    }
    fn open_files<'a>(
        &'a self,
        _agent_id: &'a str,
        paths: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Value>, String>> {
        self.0.log("openFiles", json!(paths));
        let m = self.0.m();
        if let Some(message) = s(m, "openFails") {
            return ready(Err(message));
        }
        let size = m.get("fileSize").and_then(Value::as_f64).unwrap_or(10.0);
        let mut files = Vec::new();
        for path in paths {
            let name = path.rsplit('/').next().unwrap_or(path).to_string();
            if size > 104_857_600.0 {
                return ready(Err(format!("{name} is larger than 104857600 bytes.")));
            }
            let mime = if name.ends_with(".png") {
                "image/png"
            } else {
                "text/plain"
            };
            files.push(json!({ "name": name, "path": path, "mimeType": mime }));
        }
        ready(Ok(files))
    }
    fn link_by_key_exists(&self, _c: &str, _p: &str, _t: &str) -> bool {
        self.0.m().get("linkByKey") == Some(&json!(true))
    }
    fn ping_count(&self, _c: &str, _p: &str, _t: &str) -> usize {
        self.0
            .m()
            .get("pingCount")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize
    }
    fn save_pings(&self, input: PingInput) -> Result<(), String> {
        self.0.log(
            "savePings",
            json!({
                "connectionId": input.connection_id, "platformChannelId": input.platform_channel_id, "threadKey": input.thread_key,
                "userIds": input.user_ids, "agentId": input.agent_id, "text": input.text,
            }),
        );
        if self.0.m().get("savePingsFails") == Some(&json!(true)) {
            Err("disk full".into())
        } else {
            Ok(())
        }
    }
    fn has_history_source(&self) -> bool {
        self.0.m().get("historySource").is_some()
    }
    fn read_link_history<'a>(
        &'a self,
        link: &'a MessagingLink,
        scope: &'a str,
        limit: u64,
        filter: &'a HistoryFilter,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        self.0.log("linkHistory", json!({ "linkId": link.link_id, "scope": scope, "limit": limit, "filter": filter.to_json() }));
        let source = self.0.m()["historySource"].clone();
        ready(match source {
            Value::String(f) if f == "fail" => Err("x".into()),
            Value::Null => Ok(None),
            history => Ok(Some(history)),
        })
    }
    fn save_memory(
        &self,
        connection_id: &str,
        text: &str,
        memory_id: Option<&str>,
        source_turn_id: &str,
        command_id: &str,
    ) -> Result<String, String> {
        let mut input = Map::new();
        input.insert("connectionId".into(), json!(connection_id));
        input.insert("text".into(), json!(text));
        if let Some(memory_id) = memory_id {
            input.insert("memoryId".into(), json!(memory_id));
        }
        input.insert("sourceTurnId".into(), json!(source_turn_id));
        input.insert("commandId".into(), json!(command_id));
        self.0.log("saveMemory", Value::Object(input));
        match s(self.0.m(), "saveFails") {
            Some(message) => Err(message),
            None => Ok("mem-9".into()),
        }
    }
    fn memory_count(&self, _connection_id: &str) -> usize {
        3
    }
    fn memory_limit(&self) -> usize {
        50
    }
    fn delete_memory(&self, connection_id: &str, memory_id: &str) -> bool {
        self.0.log(
            "deleteMemory",
            json!({ "connectionId": connection_id, "memoryId": memory_id }),
        );
        self.0.m().get("deleted") != Some(&json!(false))
    }
}

fn configs(value: Option<&Value>) -> Vec<McpServerConfig> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|c| McpServerConfig::from_json(c).expect("config"))
        .collect()
}

fn failed<T>(v: &Value) -> Option<Result<T, ToolError>> {
    s(v, "fail").map(|m| Err(ToolError::Failed(m)))
}

impl McpHost for Fake {
    fn has_servers(&self) -> bool {
        self.0.state.get("mcp").is_some()
    }
    fn list(&self) -> Vec<McpServerConfig> {
        configs(Some(&Value::Array(self.0.servers.lock().unwrap().clone())))
    }
    fn built_in(&self) -> Vec<McpServerConfig> {
        configs(self.0.x().get("builtIn"))
    }
    fn sign_ins(&self) -> Vec<McpSignInState> {
        self.0
            .x()
            .get("signIns")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|v| McpSignInState {
                mcp_server_id: s(v, "mcpServerId").unwrap(),
                signed_in: v["signedIn"] == json!(true),
                needs_sign_in: v.get("needsSignIn").and_then(Value::as_bool),
            })
            .collect()
    }
    fn sign_in_failure(&self, config: &McpServerConfig) -> Option<String> {
        self.0
            .x()
            .get("signInFailures")
            .and_then(|f| s(f, &config.id))
    }
    fn save<'a>(&'a self, config: &'a McpServerConfig) -> BoxFuture<'a, Result<(), ToolError>> {
        self.0.log("mcp.save", config.to_json());
        if let Some(message) = s(self.0.x(), "saveFails") {
            return ready(Err(ToolError::Failed(message)));
        }
        let mut stored = config.to_json();
        if config.id.is_empty() {
            let mut created = self.0.created.lock().unwrap();
            *created += 1;
            stored["id"] = json!(format!("mcp-new-{created}"));
        }
        let mut servers = self.0.servers.lock().unwrap();
        match servers.iter().position(|c| c["id"] == stored["id"]) {
            Some(at) => servers[at] = stored,
            None => servers.push(stored),
        }
        ready(Ok(()))
    }
    fn set_enabled<'a>(
        &'a self,
        mcp_server_id: &'a str,
        enabled: bool,
    ) -> BoxFuture<'a, Result<(), ToolError>> {
        self.0.log(
            "mcp.setEnabled",
            json!({ "id": mcp_server_id, "enabled": enabled }),
        );
        for server in self.0.servers.lock().unwrap().iter_mut() {
            if server["id"] == json!(mcp_server_id) {
                server["enabled"] = json!(enabled);
            }
        }
        ready(Ok(()))
    }
    fn remove<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, Result<(), ToolError>> {
        self.0.log("mcp.remove", json!(mcp_server_id));
        self.0
            .servers
            .lock()
            .unwrap()
            .retain(|c| c["id"] != json!(mcp_server_id));
        ready(Ok(()))
    }
    fn inspect<'a>(
        &'a self,
        config: &'a McpServerConfig,
        tested: bool,
    ) -> BoxFuture<'a, Result<McpProbeOutcome, ToolError>> {
        self.0
            .log("mcp.inspect", json!({ "id": config.id, "tested": tested }));
        let inspect = self.0.x().get("inspect");
        let outcome = inspect
            .and_then(|i| i.get(&config.id).or_else(|| i.get("*")))
            .cloned()
            .unwrap_or(json!({ "toolCount": 1, "error": null, "tools": ["t"], "needs": null }));
        ready(
            failed(&outcome)
                .unwrap_or_else(|| Ok(McpProbeOutcome::from_json(&outcome).expect("outcome"))),
        )
    }
    fn sign_in_offer<'a>(&'a self, config: &'a McpServerConfig) -> BoxFuture<'a, SignInOffer> {
        self.0.log("mcp.signInOffer", json!(config.id));
        let offers = self.0.x().get("offers");
        let offer = offers
            .and_then(|o| s(o, &config.id).or_else(|| s(o, "*")))
            .unwrap_or_else(|| "none".into());
        ready(match offer.as_str() {
            "offered" => SignInOffer::Offered,
            "refused" => SignInOffer::Refused,
            _ => SignInOffer::None,
        })
    }
    fn redact(&self, text: &str) -> String {
        scrub(text)
    }
    fn for_agent(&self, _agent_id: &str) -> Vec<McpServerConfig> {
        match self.0.x().get("forAgent") {
            Some(list) => configs(Some(list)),
            None => self.list(),
        }
    }
    fn allows_agent(&self, mcp_server_id: &str, _agent_id: &str) -> bool {
        !self
            .0
            .x()
            .get("denied")
            .and_then(Value::as_array)
            .is_some_and(|d| d.contains(&json!(mcp_server_id)))
    }
    fn call_tool<'a>(
        &'a self,
        config: &'a McpServerConfig,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<McpCallAnswer, ToolError>> {
        self.0.log(
            "mcp.callTool",
            json!({ "id": config.id, "name": name, "args": arguments }),
        );
        let answer = self
            .0
            .x()
            .get("callAnswer")
            .cloned()
            .unwrap_or(json!({ "result": { "content": [{ "type": "text", "text": "ok" }] } }));
        ready(failed(&answer).unwrap_or_else(|| {
            Ok(match s(&answer, "error") {
                Some(error) => McpCallAnswer::Error(error),
                None => McpCallAnswer::Result(answer["result"].clone()),
            })
        }))
    }
    fn computer_use_enabled(&self, _agent_id: &str) -> bool {
        // `agentComputerUseEnabled`: on unless the agent turned it off.
        self.agent().get("computerUse") != Some(&json!(false))
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> String {
        self.public_thread(thread_id)
    }
    fn await_tool_approval<'a>(
        &'a self,
        approval: Approval,
        options: ApprovalOptions,
    ) -> BoxFuture<'a, Result<Decision, ToolError>> {
        ready(self.approve(approval, options))
    }
    fn requested_by_person(&self, _agent_id: &str, _turn_id: &str, _thread_id: &str) -> bool {
        self.0.requested()
    }
    fn messaging_link_for_thread(&self, _thread_id: &str) -> bool {
        self.0.m().get("link").is_some()
    }
    fn channel_for_thread(&self, _thread_id: &str) -> Option<String> {
        s(&self.0.state, "channel")
    }
    fn local_request_holds<'a>(
        &'a self,
        _c: &'a str,
        _a: &'a str,
        _t: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, bool> {
        self.0.log("localRequestHolds", json!(token));
        let held = self
            .0
            .state
            .get("heldTokens")
            .and_then(Value::as_array)
            .is_some_and(|h| h.contains(&json!(token)));
        ready(held)
    }
    fn turn_has_card(
        &self,
        _agent_id: &str,
        _thread_id: &str,
        turn_id: &str,
        item_type: &str,
    ) -> bool {
        self.0
            .state
            .get("snapshotMessages")
            .and_then(Value::as_array)
            .is_some_and(|m| {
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
        self.card(agent_id, thread_id, turn_id, card);
        Ok(())
    }
    fn record_mcp_server_adder<'a>(
        &'a self,
        _agent_id: &'a str,
        _turn_id: &'a str,
        config: &'a McpServerConfig,
    ) -> BoxFuture<'a, ()> {
        let member = s(&self.0.state, "memberId");
        let remote = |id: &str| {
            self.0
                .state
                .get("remotePeople")
                .and_then(Value::as_array)
                .is_some_and(|p| p.contains(&json!(id)))
        };
        if self.0.requested()
            && let Some(member) = member.filter(|m| remote(m))
        {
            self.0.log(
                "owners.added",
                json!({ "id": config.id, "personId": member }),
            );
        }
        ready(())
    }
    fn mcp_server_owners_removed<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, ()> {
        self.0.log("owners.removed", json!(mcp_server_id));
        ready(())
    }
    fn register_secret_values(&self, values: &[String]) {
        self.0
            .redactor
            .lock()
            .unwrap()
            .register_secret_values(values.iter().map(String::as_str), false);
    }
    fn redact_text(&self, text: &str) -> String {
        self.0.redactor.lock().unwrap().redact_text(text)
    }
    fn env_var(&self, _name: &str) -> Option<String> {
        None
    }
    fn relays_mcp_server(&self, _thread_id: &str, _config: &McpServerConfig) -> Option<bool> {
        self.0
            .state
            .get("relay")
            .map(|r| r["relays"] == json!(true))
    }
    fn call_relayed_mcp_tool<'a>(
        &'a self,
        _thread_id: &'a str,
        config: &'a McpServerConfig,
        tool: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<McpCallAnswer>, ToolError>> {
        let Some(relay) = self.0.state.get("relay") else {
            return ready(Ok(None));
        };
        self.0.log(
            "relayCall",
            json!({ "id": config.id, "tool": tool, "args": arguments }),
        );
        ready(Ok(relay.get("answer").filter(|a| !a.is_null()).map(
            |a| match s(a, "error") {
                Some(error) => McpCallAnswer::Error(error),
                None => McpCallAnswer::Result(a["result"].clone()),
            },
        )))
    }
}

// ---------------------------------------------------------------- the scenarios

fn gate_from(v: &Value) -> Gate {
    Gate::from_json(v)
}

fn call_of(scenario: &Value) -> ToolCall {
    let mut call = ToolCall::new(
        "thread-1",
        "turn-1",
        "call-1",
        scenario["tool"].as_str().unwrap(),
        scenario["arguments"].clone(),
    );
    if scenario["argumentsMissing"] == json!(true) {
        call.arguments = None;
    }
    call
}

/// The answer as the TypeScript sends it: `{ result }` or `{ error: message }`.
fn outcome_json(outcome: NetOutcome) -> Option<Value> {
    match outcome {
        NetOutcome::Answer(v) => Some(json!({ "result": v })),
        NetOutcome::Error(message) => Some(json!({ "error": message })),
        NetOutcome::Cancelled | NetOutcome::NotHandled => None,
    }
}

fn expected_at(scenario: &Value, index: usize) -> Option<Value> {
    let response = scenario["responses"].as_array().unwrap().get(index)?;
    assert!(
        response.get("crash").is_none(),
        "{}: the recording crashed: {response}",
        scenario["name"]
    );
    if response.get("none").is_some() {
        return None;
    }
    Some(match response.get("error") {
        Some(error) => json!({ "error": error["message"] }),
        None => json!({ "result": response["result"] }),
    })
}

fn expected(scenario: &Value) -> Option<Value> {
    expected_at(scenario, 0)
}

#[tokio::test]
async fn router_scenarios_match_the_typescript() {
    let redactor = Arc::new(Mutex::new(Redactor::new()));
    let mut checked = 0;
    let mut mismatches: Vec<String> = Vec::new();
    for scenario in fixture()["scenarios"].as_array().unwrap() {
        let name = scenario["name"].as_str().unwrap();
        let state = scenario["state"].clone();
        let approvals: VecDeque<String> = state
            .get("approvals")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|d| d.as_str().unwrap().to_string()).collect())
            .unwrap_or_else(|| VecDeque::from(["accept".to_string()]));
        let servers = state
            .get("mcp")
            .and_then(|x| x.get("list"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let core = Arc::new(Core {
            gate: gate_from(&scenario["gate"]),
            state,
            fx: Mutex::new(Vec::new()),
            approvals: Mutex::new(approvals),
            servers: Mutex::new(servers),
            created: Mutex::new(0),
            failures: ToolFailures::new(),
            redactor: redactor.clone(),
        });
        let fake = Arc::new(Fake(core.clone()));
        let mcp = Arc::new(McpTools::new(fake.clone()));
        let handlers: Vec<Arc<dyn NetHandler>> = vec![
            Arc::new(WebTools::new(fake.clone())),
            Arc::new(FeedbackTools::new(fake.clone())),
            Arc::new(MessagingTools::new(fake.clone())),
            mcp.clone(),
        ];
        let router = NetRouter::new(fake.clone(), handlers);
        let call = call_of(scenario);
        let cancel = CancellationToken::new();
        let got = if call.tool == "tool_call" {
            // The caller resolves `tool_call`: a codebot tool goes to the routers, a user MCP tool of an antigravity
            // agent to `user_mcp_tool`, and anything else gets the tool catalog's failure.
            let provider = core
                .state
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("codex");
            let answer = if provider == "antigravity" {
                let agent = NetRouterHost::agent_for_thread(fake.as_ref(), &call.thread_id);
                mcp.user_mcp_tool(&call, agent.as_deref(), &cancel).await
            } else {
                None
            };
            match answer {
                Some(outcome) => outcome_json(outcome),
                None => {
                    // Not an MCP call: the TypeScript answers with the tool catalog's failure.
                    let want = expected(scenario).unwrap();
                    assert_eq!(
                        want["result"]["success"],
                        json!(false),
                        "{name}: expected a catalog failure"
                    );
                    assert!(
                        core.fx.lock().unwrap().is_empty()
                            && scenario["effects"].as_array().unwrap().is_empty(),
                        "{name}"
                    );
                    checked += 1;
                    continue;
                }
            }
        } else {
            outcome_json(router.call(&call, &cancel).await)
        };
        let mut got = vec![got];
        let mut want = vec![expected(scenario)];
        for (index, next) in scenario
            .get("then")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .enumerate()
        {
            let mut call = ToolCall::new(
                "thread-1",
                "turn-1",
                "call-1",
                next["tool"].as_str().unwrap(),
                next["arguments"].clone(),
            );
            if next.get("arguments").is_none() {
                call.arguments = None;
            }
            got.push(outcome_json(router.call(&call, &cancel).await));
            want.push(expected_at(scenario, index + 1));
        }
        let effects = Value::Array(core.fx.lock().unwrap().clone());
        if got != want {
            mismatches.push(format!(
                "{name}: answer\n  rust: {}\n  ts:   {}",
                json!(got),
                json!(want)
            ));
        } else if effects != scenario["effects"] {
            mismatches.push(format!(
                "{name}: effects\n  rust: {effects}\n  ts:   {}",
                scenario["effects"]
            ));
        }
        checked += 1;
    }
    assert!(
        mismatches.is_empty(),
        "{} of {checked} scenarios differ:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    assert!(checked >= 140, "{checked} scenarios");
}

// ---------------------------------------------------------------- the pure parts

fn outbound_json(tool: &str, call: OutboundCall) -> Value {
    match call {
        OutboundCall::ListPlaces { connection } => {
            let mut out = json!({ "tool": tool });
            if let Some(c) = connection {
                out["connection"] = json!(c);
            }
            out
        }
        OutboundCall::History {
            connection,
            place,
            limit,
            filter,
        } => {
            json!({ "tool": tool, "connection": connection, "place": place, "limit": limit, "filter": filter.to_json() })
        }
        OutboundCall::Post {
            connection,
            place,
            reply_to,
            text,
            files,
            embeds,
        } => json!({
            "tool": tool, "connection": connection, "place": place, "replyTo": reply_to, "text": text, "files": files, "embeds": embeds,
        }),
    }
}

fn inbound_json(tool: &str, call: InboundCall) -> Value {
    match call {
        InboundCall::Remember { text, memory_id } => {
            let mut out = json!({ "tool": tool, "text": text });
            if let Some(m) = memory_id {
                out["memoryId"] = json!(m);
            }
            out
        }
        InboundCall::Forget { memory_id } => json!({ "tool": tool, "memoryId": memory_id }),
        InboundCall::History {
            scope,
            limit,
            filter,
        } => {
            json!({ "tool": tool, "scope": scope, "limit": limit, "filter": filter.to_json() })
        }
    }
}

#[test]
fn messaging_arguments_match_zod() {
    let cases = fixture()["messagingParse"].as_array().unwrap();
    for case in cases {
        let tool = case["tool"].as_str().unwrap();
        let args = (case["argsMissing"] != json!(true)).then(|| &case["args"]);
        assert_eq!(
            json!(messaging::is_outbound_call(tool, args)),
            case["isOutbound"],
            "{case}"
        );
        let outbound = match messaging::parse_outbound_tool(tool, args) {
            Ok(call) => outbound_json(tool, call),
            Err(error) => json!({ "error": error }),
        };
        assert_eq!(outbound, case["outbound"], "outbound {}", case["args"]);
        let inbound = match messaging::parse_tool(tool, args) {
            Ok(call) => inbound_json(tool, call),
            Err(error) => json!({ "error": error }),
        };
        assert_eq!(inbound, case["inbound"], "inbound {}", case["args"]);
    }
    assert!(cases.len() >= 1000);
}

#[test]
fn bounded_history_matches() {
    for case in fixture()["histories"].as_array().unwrap() {
        let got = messaging::bounded_history(case["messages"].as_array().unwrap());
        assert_eq!(Value::Array(got), case["out"]);
    }
}

#[test]
fn feedback_contract_matches() {
    let d = fixture();
    for case in d["parsedFeedback"].as_array().unwrap() {
        let got = feedback::parse_feedback(&case["input"]).map_or(Value::Null, |f| f.to_json());
        assert_eq!(got, case["out"], "{}", case["input"]);
    }
    for case in d["previews"].as_array().unwrap() {
        let parsed = feedback::parse_feedback(&case["feedback"]).expect("parsed");
        assert_eq!(json!(feedback::feedback_preview(&parsed)), case["out"]);
    }
    for case in d["forms"].as_array().unwrap() {
        let facts = facts_from(&case["facts"]);
        let details = &case["details"];
        let bug = BugDetails {
            title: s(details, "title").unwrap_or_default(),
            description: s(details, "description").unwrap_or_default(),
            reproduction: s(details, "reproduction").unwrap_or_default(),
            area: s(details, "area"),
            severity: s(details, "severity"),
            provider: s(details, "provider"),
            provider_version: s(details, "providerVersion"),
        };
        assert_eq!(
            json!(feedback::bug_report_form_url(&facts, &bug)),
            case["bug"],
            "{case}"
        );
        let phone = case["phone"].as_object().map(|p| FeedbackPhone {
            platform: p["platform"].as_str().unwrap().into(),
            app_version: p["appVersion"].as_str().unwrap().into(),
            system: p["system"].as_str().unwrap().into(),
            network: p["network"].as_str().unwrap().into(),
            log: String::new(),
        });
        assert_eq!(
            json!(feedback::mobile_bug_report_form_url(
                &bug,
                phone.as_ref(),
                &facts
            )),
            case["mobile"],
            "{case}"
        );
        let f = &case["feature"];
        let feature = FeatureDetails {
            title: s(f, "title").unwrap_or_default(),
            kind_type: s(f, "type"),
            problem: s(f, "problem").unwrap_or_default(),
            proposal: s(f, "proposal").unwrap_or_default(),
        };
        assert_eq!(
            json!(feedback::feature_request_form_url(&feature)),
            case["idea"],
            "{case}"
        );
    }
    for case in d["providerFacts"].as_array().unwrap() {
        let (provider, version) = feedback::bug_report_provider_facts(
            case["provider"].as_str().unwrap(),
            case["version"].as_str().unwrap(),
        );
        assert_eq!(
            json!({ "provider": provider, "providerVersion": version }),
            case["out"]
        );
    }
}
