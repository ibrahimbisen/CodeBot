//! `send_message` between two chats of the same agent: the main chat and the threads of one agent.
use codebot_agent_host::tools::client::ToolClient;
use codebot_agent_host::tools::dispatch::Cx;
use codebot_agent_host::tools::env::{Fut, Res, ToolEnv, ready};
use codebot_agent_host::tools::send::send_message;
use codebot_agent_host::tools::state::RouterState;
use codebot_runtime::agent_client::RequestId;
use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::ToolError;
use serde_json::{Value, json};
use std::cell::RefCell;

const AGENT: &str = "agent-1";
const MAIN_THREAD: &str = "main-thread";

struct Task {
    id: &'static str,
    thread: &'static str,
    origin: &'static str,
    title: &'static str,
    open: bool,
    routine: bool,
}

struct Env {
    tasks: Vec<Task>,
    channel_thread: Option<&'static str>,
    link_thread: Option<&'static str>,
    messaging_answer: bool,
    remote_member: bool,
    deliveries: Vec<Value>,
    /// The members that are limited on the agent, and the audience that a message from another chat carried.
    limited: Vec<String>,
    carried: Option<Vec<String>>,
    enqueued: RefCell<Vec<Value>>,
}

impl Env {
    fn new() -> Self {
        let task = |id, thread, origin, title, open, routine| Task { id, thread, origin, title, open, routine };
        Self {
            tasks: vec![
                task("t1", "th1", "user", "Research", true, false),
                task("t2", "th2", "user", "Draft", true, false),
                task("t3", "th3", "user", "Old", false, false),
                task("tr", "thr", "user", "Nightly", true, true),
                task("ta", "tha", "agent", "Started", true, false),
            ],
            channel_thread: Some("thc"),
            link_thread: Some("thl"),
            messaging_answer: false,
            remote_member: false,
            deliveries: vec![user_delivery()],
            limited: Vec::new(),
            carried: None,
            enqueued: RefCell::default(),
        }
    }
    fn task_of_thread(&self, thread: &str) -> Option<&Task> {
        self.tasks.iter().find(|task| task.thread == thread)
    }
}

fn user_delivery() -> Value {
    json!({ "delivery": { "id": "d0", "messageId": "m0", "sender": { "kind": "user" } } })
}

fn chat_delivery(message_id: &str, from: &str, expects_reply: bool) -> Value {
    let mut delivery = json!({ "id": "d1", "messageId": message_id, "sender": { "kind": "agent", "agentId": AGENT } });
    if !expects_reply {
        delivery["expectsReply"] = json!(false);
    }
    json!({ "delivery": delivery, "senderChat": { "id": from, "title": "T" } })
}

impl ToolEnv for Env {
    fn now_ms(&self) -> f64 {
        0.0
    }
    fn random_uuid(&self) -> String {
        "u".into()
    }
    fn gate(&self) -> Gate {
        Gate::default()
    }
    fn emit_error(&self, _code: &str, _error: &ToolError, _agent_id: Option<&str>) {}
    fn redact_text(&self, text: &str) -> String {
        text.to_string()
    }
    fn redact_mcp(&self, text: &str) -> String {
        text.to_string()
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> Res<String> {
        Ok(thread_id.to_string())
    }
    fn is_execution_thread(&self, thread_id: &str) -> Res<bool> {
        Ok(self.task_of_thread(thread_id).is_some()
            || self.channel_thread == Some(thread_id)
            || self.link_thread == Some(thread_id))
    }
    fn task_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        Ok(self.task_of_thread(thread_id).map(|task| task.id.to_string()))
    }
    fn channel_for_thread(&self, thread_id: &str) -> Res<Option<String>> {
        Ok((self.channel_thread == Some(thread_id)).then(|| "channel-1".to_string()))
    }
    fn link_for_thread(&self, thread_id: &str) -> Res<Option<Value>> {
        Ok((self.link_thread == Some(thread_id)).then(|| json!({ "id": "link-1" })))
    }
    fn answers_messaging_request(&self, _agent_id: &str, _turn_id: &str) -> Res<bool> {
        Ok(self.messaging_answer)
    }
    fn is_person_thread(&self, _agent_id: &str, thread_id: &str) -> Res<bool> {
        Ok(self.task_of_thread(thread_id).is_some_and(|task| task.origin == "user" && !task.routine))
    }
    fn is_routine_thread(&self, task_id: &str) -> Res<bool> {
        Ok(self.tasks.iter().any(|task| task.id == task_id && task.routine))
    }
    fn task_has(&self, _agent_id: &str, task_id: &str) -> Res<bool> {
        Ok(self.tasks.iter().any(|task| task.id == task_id))
    }
    fn task_thread_id(&self, task_id: &str) -> Res<Option<String>> {
        Ok(self.tasks.iter().find(|task| task.id == task_id && task.open).map(|task| task.thread.to_string()))
    }
    fn task_require(&self, _agent_id: &str, task_id: &str) -> Res<Value> {
        let task = self.tasks.iter().find(|task| task.id == task_id).expect("task");
        Ok(json!({ "taskId": task.id, "title": task.title }))
    }
    fn find_deliveries_by_turn(&self, _agent_id: &str, _turn_id: &str) -> Res<Vec<Value>> {
        Ok(self.deliveries.clone())
    }
    fn sender_member(&self, _message_id: &str) -> Res<Option<Value>> {
        Ok(self.remote_member.then(|| json!({ "id": "person-2" })))
    }
    fn remote_person(&self, _person_id: &str) -> Res<bool> {
        Ok(true)
    }
    fn requester_ids(&self, _message_id: &str) -> Res<Vec<String>> {
        Ok(Vec::new())
    }
    fn sharing_limited_members(&self, _agent_id: &str) -> Res<Vec<String>> {
        Ok(self.limited.clone())
    }
    fn audience_ids(&self, _message_id: &str) -> Res<Option<Vec<String>>> {
        Ok(self.carried.clone())
    }
    fn list_agents(&self) -> Res<Vec<Value>> {
        Ok(vec![json!({ "id": AGENT })])
    }
    fn reply_reference_message_id(&self, reference: &str) -> Res<Option<String>> {
        Ok(self.deliveries.iter().find_map(|context| {
            context.pointer("/delivery/messageId").and_then(Value::as_str).filter(|id| *id == reference).map(str::to_string)
        }))
    }
    fn enqueue<'a>(&'a self, input: &'a Value) -> Fut<'a, Value> {
        self.enqueued.borrow_mut().push(input.clone());
        ready(Ok(json!({ "deliveries": [{ "id": "dq", "recipientAgentId": AGENT, "status": "queued", "position": 1 }] })))
    }
    fn steer_agent_message<'a>(&'a self, _recipient: &'a str, _delivery_id: &'a str) -> Fut<'a, Option<String>> {
        ready(Ok(None))
    }
    fn emit_queue(&self, _agent_id: &str) -> Res<()> {
        Ok(())
    }
    fn schedule_drain(&self, _agent_id: &str) -> Res<()> {
        Ok(())
    }
    fn ensure_snapshot(&self, _agent_id: &str, _thread_id: &str) -> Res<Value> {
        Ok(json!({}))
    }
    fn sync_mailbox_messages(&self, snapshot: &Value) -> Res<Value> {
        Ok(snapshot.clone())
    }
    fn emit_conversation(&self, _snapshot: &Value) -> Res<()> {
        Ok(())
    }
}

struct Client;

impl ToolClient for Client {
    fn provider(&self) -> String {
        "codex".into()
    }
    fn running(&self) -> bool {
        true
    }
    fn respond(&self, _id: &RequestId, _result: Value) {}
    fn respond_error(&self, _id: &RequestId, _code: i64, _message: &str) -> Result<(), String> {
        Ok(())
    }
    fn deferred_mcp_tools(&self, _thread_id: &str) -> bool {
        false
    }
}

/// The error text, or the enqueued input.
fn send(env: &Env, thread: &str, recipients: Value, extra: Value) -> Result<Value, String> {
    let mut arguments = json!({ "recipientAgentIds": recipients, "text": "hello" });
    for (key, value) in extra.as_object().expect("object") {
        arguments[key] = value.clone();
    }
    let params = json!({ "threadId": thread, "turnId": "turn-1", "callId": "call-1", "arguments": arguments });
    let router = RouterState::default();
    let client = Client;
    let cx = Cx { env, state: &router, client: &client };
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
    let before = env.enqueued.borrow().len();
    match runtime.block_on(send_message(&cx, &params, AGENT)) {
        Ok(_) => {
            let enqueued = env.enqueued.borrow();
            assert_eq!(enqueued.len(), before + 1);
            Ok(enqueued[before].clone())
        }
        Err(error) => {
            assert_eq!(env.enqueued.borrow().len(), before, "a refused message must not be queued");
            Err(error.message())
        }
    }
}

fn own(task: &str) -> Result<Value, String> {
    send(&Env::new(), MAIN_THREAD, json!([AGENT]), json!({ "taskId": task }))
}

#[test]
fn the_main_chat_reaches_a_thread_that_the_user_opened() {
    let input = send(&Env::new(), MAIN_THREAD, json!([AGENT]), json!({ "taskId": "t1" })).expect("sent");
    assert_eq!(input["taskId"], "t1");
    assert_eq!(input["sender"], json!({ "kind": "agent", "agentId": AGENT }));
    assert_eq!(input["senderChat"], json!({ "id": "main", "title": "Main chat" }));
    assert_eq!(input["expectsReply"], false);
    assert!(input.get("senderTaskId").is_none(), "it is not a task report");
}

#[test]
fn the_main_chat_reaches_a_task_that_it_started() {
    assert_eq!(own("ta").expect("sent")["taskId"], "ta");
}

#[test]
fn a_thread_reaches_the_main_chat() {
    let input = send(&Env::new(), "th1", json!([AGENT]), json!({ "taskId": "main" })).expect("sent");
    assert!(input.get("taskId").is_none());
    assert_eq!(input["senderChat"], json!({ "id": "t1", "title": "Research" }));
    assert!(input.get("senderTaskId").is_none());
}

#[test]
fn a_thread_reaches_another_thread() {
    let input = send(&Env::new(), "th1", json!([AGENT]), json!({ "taskId": "t2" })).expect("sent");
    assert_eq!(input["taskId"], "t2");
    assert_eq!(input["senderChat"]["id"], "t1");
}

#[test]
fn a_reply_is_asked_for_only_when_the_agent_says_so() {
    let input = send(&Env::new(), MAIN_THREAD, json!([AGENT]), json!({ "taskId": "t1", "expectsReply": true })).expect("sent");
    assert_eq!(input["expectsReply"], true);
}

#[test]
fn a_reply_goes_back_to_the_sending_chat_and_ends_the_exchange() {
    let mut env = Env::new();
    env.deliveries = vec![chat_delivery("m1", "main", true)];
    let input = send(&env, "th1", json!([AGENT]), json!({ "taskId": "main", "replyToMessageId": "m1", "expectsReply": true })).expect("sent");
    assert_eq!(input["replyToMessageId"], "m1");
    assert_eq!(input["expectsReply"], false, "a reply never asks for a reply");
    assert_eq!(input["senderChat"]["id"], "t1");
    // The reply goes to the chat that sent the request, no other.
    let wrong = send(&env, "th1", json!([AGENT]), json!({ "taskId": "t2", "replyToMessageId": "m1" }));
    assert!(wrong.is_err());
}

#[test]
fn a_message_that_asks_for_no_reply_cannot_be_answered() {
    let mut env = Env::new();
    env.deliveries = vec![chat_delivery("m1", "main", false)];
    assert!(send(&env, "th1", json!([AGENT]), json!({ "taskId": "main", "replyToMessageId": "m1" })).is_err());
}

#[test]
fn a_turn_that_another_chat_started_cannot_start_a_new_exchange() {
    let mut env = Env::new();
    env.deliveries = vec![chat_delivery("m1", "main", true)];
    assert!(send(&env, "th1", json!([AGENT]), json!({ "taskId": "t2" })).is_err());
    assert!(send(&env, "th1", json!([AGENT]), json!({ "taskId": "main" })).is_err());
}

#[test]
fn a_chat_cannot_message_itself() {
    assert!(own("main").is_err());
    let error = send(&Env::new(), "th1", json!([AGENT]), json!({ "taskId": "t1" })).expect_err("self");
    assert!(error.contains("cannot message itself"));
}

#[test]
fn without_a_target_the_old_error_names_the_way() {
    let error = send(&Env::new(), MAIN_THREAD, json!([AGENT]), json!({})).expect_err("self");
    assert!(error.contains("An agent cannot message itself."));
    assert!(error.contains("taskId"));
}

#[test]
fn an_archived_unknown_or_routine_thread_gives_an_error() {
    assert!(own("t3").expect_err("archived").contains("archived"));
    assert!(own("nope").expect_err("unknown").contains("no thread"));
    assert!(own("tr").is_err());
}

#[test]
fn task_id_needs_the_own_agent_as_the_only_recipient() {
    assert!(send(&Env::new(), MAIN_THREAD, json!(["other"]), json!({ "taskId": "t1" })).is_err());
    assert!(send(&Env::new(), MAIN_THREAD, json!([AGENT, "other"]), json!({ "taskId": "t1" })).is_err());
}

#[test]
fn a_routine_a_channel_and_an_external_chat_stay_closed() {
    let env = Env::new();
    assert!(send(&env, "thr", json!([AGENT]), json!({ "taskId": "main" })).is_err(), "routine thread");
    assert!(send(&env, "thc", json!([AGENT]), json!({ "taskId": "main" })).is_err(), "channel");
    assert!(send(&env, "thl", json!([AGENT]), json!({ "taskId": "main" })).is_err(), "external chat link");
    let mut env = Env::new();
    env.messaging_answer = true;
    assert!(send(&env, MAIN_THREAD, json!([AGENT]), json!({ "taskId": "t1" })).is_err(), "external chat request");
}

#[test]
fn a_turn_of_a_routine_or_another_person_or_an_agent_stays_closed() {
    let mut env = Env::new();
    env.deliveries = vec![json!({ "delivery": { "id": "d", "messageId": "m", "sender": { "kind": "routine" } } })];
    assert!(send(&env, MAIN_THREAD, json!([AGENT]), json!({ "taskId": "t1" })).is_err(), "routine run");
    let mut env = Env::new();
    env.remote_member = true;
    assert!(send(&env, MAIN_THREAD, json!([AGENT]), json!({ "taskId": "t1" })).is_err(), "another person");
    let mut env = Env::new();
    env.deliveries = vec![json!({ "delivery": { "id": "d", "messageId": "m", "sender": { "kind": "agent", "agentId": "other" } } })];
    assert!(send(&env, MAIN_THREAD, json!([AGENT]), json!({ "taskId": "t1" })).is_err(), "teammate request");
    // A started task is not a thread of the user, so it cannot start an exchange.
    assert!(send(&Env::new(), "tha", json!([AGENT]), json!({ "taskId": "main" })).is_err(), "started task");
}

#[test]
fn a_turn_with_a_limited_asker_cannot_send_to_another_chat_of_its_agent() {
    let mut env = Env::new();
    env.remote_member = true;
    env.limited = vec!["person-2".into()];
    let error = send(&env, "th1", json!([AGENT]), json!({ "taskId": "t2" })).expect_err("closed");
    assert!(error.contains("another chat of this agent is closed"), "{error}");
    // A message from another chat that carries a limited person closes it too, along the chain.
    let mut chain = Env::new();
    chain.limited = vec!["person-2".into()];
    chain.deliveries = vec![chat_delivery("m1", "main", true)];
    chain.carried = Some(vec!["person-2".into()]);
    assert!(send(&chain, "th1", json!([AGENT]), json!({ "taskId": "t2" })).is_err());
}

#[test]
fn a_turn_without_a_limited_asker_sends_on_and_the_audience_goes_on_with_the_message() {
    // Another limited member exists, but did not ask in this turn: the message goes, and it carries the audience record.
    let mut env = Env::new();
    env.limited = vec!["person-9".into()];
    let input = send(&env, "th1", json!([AGENT]), json!({ "taskId": "t2" })).expect("sent");
    assert_eq!(input["audienceIds"], json!([]), "the record is there, so the other chat does not take every limited member");
}
