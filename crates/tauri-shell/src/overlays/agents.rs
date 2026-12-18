//! The agent service behind the island's critical actions and the dock's messages.
//!
//! Electron calls `AgentService` for them (`src/main/dynamic-island-actions.ts`, and `sendMessage` of the dock in
//! `src/main/application-services.ts`): `sendMessage`, `interrupt`, `respondToPrompt`, `respondToApproval`,
//! `startTask` and `channels.command`. These are the methods behind the renderer's own channels `agent:send-message`,
//! `agent:interrupt`, `agent:respond-to-prompt`, `agent:respond-to-approval`, `agent:tasks:start` and
//! `agent:channels:command`, with the same sender (the app's user) and the same prompt rights (privileged), so the
//! shell calls the core's method of that channel with the renderer's scoped payload (`{serverId, payload}`). The
//! calls work as soon as the core has the method (the Rust agent service, RT-WIRE3 and REV-THREADS); before that they
//! fail with `error.app.notReady`, as Electron's do before its services start. Calls for another server are refused
//! go the same way: the core routes the channel to the other server (or refuses an unknown one).
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use codebot_runtime::display_references::chat_tag_references;
use codebot_runtime::js_text::{js_regex, utf16_len};
use serde_json::{Value, json};

use super::TEXT_NOT_READY;
use super::contract::{DockAction, IslandAction};

/// One agent service call: the channel whose core method does the work, the server and the payload.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentCall {
    pub channel: &'static str,
    pub server_id: String,
    pub payload: Value,
}

fn field(value: &Value, key: &str) -> Value {
    value.get(key).cloned().unwrap_or(Value::Null)
}

fn server(value: &Value) -> String {
    value.get("serverId").and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `performDynamicIslandCriticalAction` for the four critical actions (`IslandAction::critical`).
pub fn island_call(action: &IslandAction) -> AgentCall {
    let value = &action.value;
    let (channel, keys): (&'static str, &[&str]) = match action.kind.as_str() {
        "send-message" => ("agent:send-message", &["agentId", "text", "clientMessageId"]),
        "stop-agent" => ("agent:interrupt", &["agentId", "turnId"]),
        "answer-prompt" => ("agent:respond-to-prompt", &["requestId", "answers"]),
        _ => ("agent:respond-to-approval", &["requestId", "decision"]),
    };
    let payload = keys.iter().map(|key| ((*key).to_owned(), field(value, key))).collect();
    AgentCall { channel, server_id: server(value), payload: Value::Object(payload) }
}

/// The dock's `sendMessage` for `send` and `start-thread`.
pub fn dock_call(action: &DockAction) -> AgentCall {
    let value = &action.value;
    let server_id = server(value);
    if action.kind == "start-thread" {
        let payload = json!({
            "agentId": field(value, "agentId"),
            "text": field(value, "text"),
            "clientMessageId": field(value, "clientMessageId"),
        });
        let mut payload = payload;
        add_attachments(&mut payload, value);
        return AgentCall { channel: "agent:tasks:start", server_id, payload };
    }
    let seat = field(value, "seat");
    let text = value.get("text").and_then(Value::as_str).unwrap_or_default();
    if seat["kind"] == "channel" {
        let payload = json!({
            "type": "send",
            "operationId": field(value, "clientMessageId"),
            "channelId": field(&seat, "id"),
            "text": text,
            "recipientAgentId": first_addressed_agent(text),
            "replyToMessageId": null,
            "attachmentDraftIds": value.get("attachmentDraftIds").cloned().unwrap_or_else(|| json!([])),
        });
        return AgentCall { channel: "agent:channels:command", server_id, payload };
    }
    let mut payload = json!({ "agentId": field(&seat, "id") });
    if let Some(task_id) = value.get("taskId") {
        payload["taskId"] = task_id.clone();
    }
    payload["text"] = json!(text);
    payload["clientMessageId"] = field(value, "clientMessageId");
    add_attachments(&mut payload, value);
    AgentCall { channel: "agent:send-message", server_id, payload }
}

/// The draft attachments of a dock message (pasted or dropped pictures and files), when it has any.
fn add_attachments(payload: &mut Value, action: &Value) {
    if let Some(ids) = action.get("attachmentDraftIds").filter(|ids| ids.as_array().is_some_and(|ids| !ids.is_empty())) {
        payload["attachmentDraftIds"] = ids.clone();
    }
}

/// `ADDRESS_SEPARATORS` of `packages/contracts/src/chat-tag-references.ts` (flags `iu`).
const ADDRESS_SEPARATORS: &str = r"^(?:[\s,]|and\b|&|@everyone(?![\p{L}\p{N}_'’-]))*";

/// `leadingAddress(text).mentions[0]?.id ?? null`: the first agent tagged at the start of a channel message (only
/// separators, `and`, `&`, `@everyone` and quotes before it).
pub fn first_addressed_agent(text: &str) -> Option<String> {
    let separators = js_regex(ADDRESS_SEPARATORS, true, true);
    let units: Vec<u16> = text.encode_utf16().collect();
    let mut end = 0;
    let references = chat_tag_references(text);
    for reference in references.iter().map(Some).chain(std::iter::once(None)) {
        let stop = reference.map_or(units.len(), |reference| reference.start).max(end);
        let gap = String::from_utf16_lossy(&units[end..stop]);
        let matched = separators.find(&gap).ok().flatten().map_or(0, |found| utf16_len(found.as_str()));
        let reference = reference?;
        if (reference.kind != "agent" && reference.kind != "quote") || matched != utf16_len(&gap) {
            return None;
        }
        if reference.kind == "agent" {
            return Some(reference.id.clone());
        }
        end = reference.end;
    }
    None
}

/// The answer of an agent service call.
pub type Reply = Pin<Box<dyn Future<Output = Result<Value, String>> + Send>>;

/// The agent service as the overlays reach it (the in-process core in the shell, a fake in the tests).
pub trait AgentService: Send + Sync {
    fn has_method(&self, method: &str) -> bool;
    fn request(&self, method: &'static str, params: Value) -> Reply;
}

impl AgentService for Arc<crate::core::Core> {
    fn has_method(&self, method: &str) -> bool {
        crate::core::Core::has_method(self, method)
    }

    fn request(&self, method: &'static str, params: Value) -> Reply {
        let core = Arc::clone(self);
        Box::pin(async move {
            crate::core::Core::request(&core, method, params).await.map_err(crate::contract::rejection)
        })
    }
}

/// Runs one call: a missing service or method is "not ready". The core routes a call for another server itself.
pub async fn run(service: Option<&dyn AgentService>, call: AgentCall) -> Result<Value, String> {
    let Some(service) = service.filter(|service| service.has_method(call.channel)) else {
        return Err(TEXT_NOT_READY.into());
    };
    service.request(call.channel, json!({ "serverId": call.server_id, "payload": call.payload })).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn island(value: Value) -> IslandAction {
        super::super::contract::island_action(&value).expect("valid island action")
    }

    fn dock(value: Value) -> DockAction {
        super::super::contract::dock_action(&value).expect("valid dock action")
    }

    #[test]
    fn island_actions_call_the_renderer_channels_of_the_agent_service() {
        let send = island(json!({
            "type": "send-message", "serverId": "local", "agentId": "a1", "text": "hi", "clientMessageId": "c1"
        }));
        assert_eq!(
            island_call(&send),
            AgentCall {
                channel: "agent:send-message",
                server_id: "local".into(),
                payload: json!({ "agentId": "a1", "text": "hi", "clientMessageId": "c1" }),
            }
        );
        let stop = island(json!({ "type": "stop-agent", "serverId": "local", "agentId": "a1", "turnId": "t1" }));
        assert_eq!(island_call(&stop).channel, "agent:interrupt");
        assert_eq!(island_call(&stop).payload, json!({ "agentId": "a1", "turnId": "t1" }));
        let prompt = island(json!({
            "type": "answer-prompt", "serverId": "local", "agentId": "a1", "requestId": 7, "answers": { "q": ["yes"] }
        }));
        assert_eq!(island_call(&prompt).channel, "agent:respond-to-prompt");
        assert_eq!(island_call(&prompt).payload, json!({ "requestId": 7, "answers": { "q": ["yes"] } }));
        let approval = island(json!({
            "type": "respond-approval", "serverId": "s2", "agentId": "a1", "requestId": "r1", "decision": "decline"
        }));
        assert_eq!(island_call(&approval).channel, "agent:respond-to-approval");
        assert_eq!(island_call(&approval).server_id, "s2");
        assert_eq!(island_call(&approval).payload, json!({ "requestId": "r1", "decision": "decline" }));
    }

    #[test]
    fn the_same_request_of_two_servers_goes_to_the_server_of_the_answer() {
        let answer = |server: &str, kind: &str| {
            island(json!({
                "type": kind, "serverId": server, "agentId": "developer", "requestId": 1,
                "answers": { "q": [server] }, "decision": "accept"
            }))
        };
        for kind in ["answer-prompt", "respond-approval"] {
            let (home, studio) = (answer("local", kind), answer("s2", kind));
            assert_ne!(home.critical_key(), studio.critical_key());
            let calls = Arc::new(Mutex::new(Vec::new()));
            let service = Fake { methods: vec![island_call(&home).channel], calls: Arc::clone(&calls), answer: Ok(Value::Null) };
            for action in [&studio, &home] {
                block_on(run(Some(&service), island_call(action))).expect("answered");
            }
            let servers: Vec<Value> = calls.lock().unwrap().iter().map(|(_, params)| params["serverId"].clone()).collect();
            assert_eq!(servers, [json!("s2"), json!("local")]);
            assert_eq!(calls.lock().unwrap()[0].1["payload"]["requestId"], 1);
            if kind == "answer-prompt" {
                assert_eq!(calls.lock().unwrap()[0].1["payload"]["answers"], json!({ "q": ["s2"] }));
            }
        }
    }

    #[test]
    fn dock_sends_go_to_a_task_a_thread_a_channel_or_the_agent() {
        let start = dock(json!({
            "type": "start-thread", "serverId": "local", "agentId": "a1", "text": "go", "clientMessageId": "c1"
        }));
        assert_eq!(dock_call(&start).channel, "agent:tasks:start");
        assert_eq!(dock_call(&start).payload, json!({ "agentId": "a1", "text": "go", "clientMessageId": "c1" }));
        let to_agent = dock(json!({
            "type": "send", "serverId": "local", "seat": { "kind": "agent", "id": "a1" }, "text": "hi",
            "clientMessageId": "c2"
        }));
        assert_eq!(dock_call(&to_agent).channel, "agent:send-message");
        assert_eq!(dock_call(&to_agent).payload, json!({ "agentId": "a1", "text": "hi", "clientMessageId": "c2" }));
        let to_task = dock(json!({
            "type": "send", "serverId": "local", "seat": { "kind": "agent", "id": "a1" }, "taskId": "t9",
            "text": "more", "clientMessageId": "c3"
        }));
        assert_eq!(
            dock_call(&to_task).payload,
            json!({ "agentId": "a1", "taskId": "t9", "text": "more", "clientMessageId": "c3" })
        );
        let to_channel = dock(json!({
            "type": "send", "serverId": "local", "seat": { "kind": "channel", "id": "ch1" },
            "text": "@[Ada](agent:ada) please look", "clientMessageId": "c4"
        }));
        assert_eq!(dock_call(&to_channel).channel, "agent:channels:command");
        assert_eq!(
            dock_call(&to_channel).payload,
            json!({
                "type": "send", "operationId": "c4", "channelId": "ch1", "text": "@[Ada](agent:ada) please look",
                "recipientAgentId": "ada", "replyToMessageId": null, "attachmentDraftIds": []
            })
        );
    }

    #[test]
    fn the_first_addressed_agent_is_leading_address_of_the_contracts() {
        let cases: &[(&str, Option<&str>)] = &[
            ("@[Ada](agent:ada) hi", Some("ada")),
            ("  , @[Ada](agent:ada) and @[Bo](agent:bo)", Some("ada")),
            ("and @[Bo](agent:bo)", Some("bo")),
            ("AND @[Bo](agent:bo)", Some("bo")),
            ("& @[Bo](agent:bo)", Some("bo")),
            ("@everyone @[Bo](agent:bo)", Some("bo")),
            ("@everyones @[Bo](agent:bo)", None),
            ("@[note](quote:workspace-file:a.ts) @[Bo](agent:bo)", Some("bo")),
            ("@[skill](skill:s1) @[Bo](agent:bo)", None),
            ("hello @[Ada](agent:ada)", None),
            ("andrew @[Ada](agent:ada)", None),
            ("@[A%20B](agent+uri:a%2Fb)", Some("a/b")),
            ("", None),
            ("no tags", None),
            ("\u{3000}@[Ada](agent:ada)", Some("ada")),
            ("😀 @[Ada](agent:ada)", None),
        ];
        for (text, expected) in cases {
            assert_eq!(first_addressed_agent(text).as_deref(), *expected, "{text:?}");
        }
    }

    struct Fake {
        methods: Vec<&'static str>,
        calls: Arc<Mutex<Vec<(String, Value)>>>,
        answer: Result<Value, String>,
    }

    impl AgentService for Fake {
        fn has_method(&self, method: &str) -> bool {
            self.methods.contains(&method)
        }

        fn request(&self, method: &'static str, params: Value) -> Reply {
            self.calls.lock().unwrap().push((method.to_owned(), params));
            let answer = self.answer.clone();
            Box::pin(async move { answer })
        }
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().expect("runtime").block_on(future)
    }

    #[test]
    fn a_call_runs_only_on_the_local_server_and_only_when_the_service_has_the_method() {
        let call = |server: &str| AgentCall {
            channel: "agent:interrupt",
            server_id: server.into(),
            payload: json!({ "agentId": "a1", "turnId": "t1" }),
        };
        assert_eq!(block_on(run(None, call("local"))), Err(TEXT_NOT_READY.to_owned()));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let without = Fake { methods: vec!["agent:list"], calls: Arc::clone(&calls), answer: Ok(Value::Null) };
        assert_eq!(block_on(run(Some(&without), call("local"))), Err(TEXT_NOT_READY.to_owned()));
        let with = Fake { methods: vec!["agent:interrupt"], calls: Arc::clone(&calls), answer: Ok(json!({ "ok": 1 })) };
        assert_eq!(block_on(run(Some(&with), call("local"))), Ok(json!({ "ok": 1 })));
        assert_eq!(block_on(run(Some(&with), call("remote-1"))), Ok(json!({ "ok": 1 })));
        assert_eq!(
            calls.lock().unwrap().as_slice(),
            &[
                (
                    "agent:interrupt".to_owned(),
                    json!({ "serverId": "local", "payload": { "agentId": "a1", "turnId": "t1" } })
                ),
                (
                    "agent:interrupt".to_owned(),
                    json!({ "serverId": "remote-1", "payload": { "agentId": "a1", "turnId": "t1" } })
                ),
            ]
        );
        let failing = Fake { methods: vec!["agent:interrupt"], calls, answer: Err("Agent not found.".into()) };
        assert_eq!(block_on(run(Some(&failing), call("local"))), Err("Agent not found.".to_owned()));
    }
}
