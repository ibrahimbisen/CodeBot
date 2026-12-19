//! The channel dispatch (`wake` and the pump) with fake hooks: no model is called.
use async_trait::async_trait;
use codebot_agent_host::channels::dispatch::{self, set_hooks as set_dispatch_hooks};
use codebot_agent_host::channels::dispatch_hooks::DispatchHooks;
use codebot_agent_host::channels::hooks::ChannelHooks;
use codebot_agent_host::channels::interrupt::interrupt_tasks;
use codebot_agent_host::channels::store::store;
use codebot_agent_host::channels::writes::ChannelChange;
use codebot_agent_host::error::AgentResult;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Log(Mutex<Vec<Value>>);

struct Hooks(Arc<Log>);
impl ChannelHooks for Hooks {
    fn agents(&self) -> Vec<Value> {
        vec![json!({ "id": "a1", "name": "Ada" }), json!({ "id": "a2", "name": "Bob" })]
    }
    fn schedule(&self, agent_id: &str) {
        self.0.0.lock().unwrap().push(json!(["schedule", agent_id]));
    }
    fn changed(&self, _: &str, _: i64, _: bool) {}
    fn queue_hold_changed(&self) {}
    fn error(&self, message: &str) {
        self.0.0.lock().unwrap().push(json!(["error", message]));
    }
}

/// The fake hooks: `answer` is what the routing turn "generates" (none: no model call is expected).
#[derive(Default)]
struct Dispatch {
    busy: bool,
    answer: Mutex<Option<Result<String, String>>>,
    prompts: Mutex<Vec<String>>,
    interrupts: Mutex<Vec<Value>>,
}
#[async_trait(?Send)]
impl DispatchHooks for Dispatch {
    fn busy(&self, _: &str, _: &str) -> bool {
        self.busy
    }
    fn usage_limited(&self, _: &str) -> bool {
        false
    }
    fn failed_over(&self, _: &str) -> bool {
        false
    }
    fn usage_limit_backup(&self, _: &str) -> bool {
        false
    }
    async fn interrupt(&self, agent_id: &str, turn_id: &str, thread_id: &str) -> AgentResult<()> {
        self.interrupts.lock().unwrap().push(json!([agent_id, turn_id, thread_id]));
        Ok(())
    }
    async fn await_drain(&self, _: &str) -> AgentResult<()> {
        Ok(())
    }
    async fn generate(&self, _: &Value, prompt: &str, _: &[Value]) -> AgentResult<String> {
        self.prompts.lock().unwrap().push(prompt.to_string());
        match self.answer.lock().unwrap().clone().expect("no model call") {
            Ok(text) => Ok(text),
            Err(message) => Err(codebot_agent_host::error::AgentError::new(message)),
        }
    }
}

async fn new_host() -> (tempfile::TempDir, Arc<AgentHost>) {
    let folder = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(folder.path().join("userData")).unwrap();
    std::fs::create_dir_all(folder.path().join("home")).unwrap();
    let host = AgentHost::new(AgentHostConfig {
        user_data: folder.path().join("userData"),
        home: folder.path().join("home"),
        app_version: "0.0.0".into(),
        db: Arc::new(MainDb::new(None)),
        services: AppServices::not_ready(),
    });
    (folder, host)
}

fn unowned_task(text: &str) -> Value {
    json!({
        "id": "t1", "channelId": "c1", "parentTaskId": null, "rootTaskId": "t1", "ownerAgentId": null, "requestMessageId": "m1",
        "instruction": text, "attachmentDraftIds": [], "expectedResult": "x", "sourceMessageIds": ["m1"], "dependencies": [],
        "resources": [], "state": "queued", "revision": 0, "assignmentCount": 0, "error": null
    })
}

/// A channel of Ada (lead) and Bob with one task that has no owner, routed by the fake answer.
async fn route(answer: Result<String, String>, text: &str) -> (Vec<Value>, Vec<Value>, Vec<String>) {
    let (_folder, host) = new_host().await;
    let log = Arc::new(Log::default());
    codebot_agent_host::channels::set_hooks(&host, Arc::new(Hooks(Arc::clone(&log))));
    let hooks = Arc::new(Dispatch { busy: true, answer: Mutex::new(Some(answer)), ..Dispatch::default() });
    set_dispatch_hooks(&host, hooks.clone());
    let text = text.to_string();
    let result = host
        .run(move |host| async move {
            let channels = store(&host);
            let draft = json!({ "name": "c", "title": "Room", "instructions": "", "members": [{ "agentId": "a1" }, { "agentId": "a2" }], "leadAgentId": "a1" });
            let channel = channels.create("c1", &draft);
            let message = codebot_agent_host::channels::commands::message(&host, "c1", Some("t1"), json!({ "kind": "member", "id": "p1", "name": "Pat" }), &text, Some("m1".into()), None);
            channels.update(&channel, ChannelChange { messages: vec![message], tasks: vec![unowned_task(&text)], ..ChannelChange::default() }, None).unwrap();
            dispatch::wake(&host, Some("c1")).unwrap();
            dispatch::idle(&host).await;
            (channels.tasks("c1").unwrap(), channels.messages("c1", None, None).unwrap())
        })
        .await
        .unwrap();
    let prompts = hooks.prompts.lock().unwrap().clone();
    (result.0, result.1, prompts)
}

#[tokio::test(flavor = "multi_thread")]
async fn routing_gives_the_task_to_each_member_the_lead_names() {
    let (tasks, messages, prompts) = route(Ok("```json\n{\"agentIds\":[\"m1\",\"m2\"]}\n```".into()), "everyone please answer").await;
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].starts_with("Select the channel members who respond. Return JSON matching this schema: {\"anyOf\""));
    assert!(prompts[0].contains(r#""lead":"m1""#) && prompts[0].contains(r#""agents":[{"id":"m1","#), "{}", prompts[0]);
    assert_eq!(tasks.len(), 2, "{tasks:?}");
    let owners: Vec<&str> = tasks.iter().map(|task| task["ownerAgentId"].as_str().unwrap()).collect();
    assert_eq!(owners, ["a1", "a2"]);
    assert_eq!(tasks[1]["sourceMessageIds"], json!(["m1"]));
    let lines: Vec<&str> = messages.iter().filter(|item| item["author"]["kind"] == "agent").map(|item| item["message"]["text"].as_str().unwrap()).collect();
    assert_eq!(lines, ["Assigned to Ada.", "Assigned to Bob."]);
}

#[tokio::test(flavor = "multi_thread")]
async fn routing_sends_an_unreadable_answer_to_the_lead_and_a_failure_pauses_the_task() {
    let (tasks, messages, _) = route(Ok("not json".into()), "hello").await;
    assert_eq!(tasks[0]["ownerAgentId"], "a1");
    assert!(messages.iter().all(|item| item["author"]["kind"] != "agent"), "the lead alone needs no line");
    let (tasks, messages, _) = route(Err("boom".into()), "hello").await;
    assert_eq!(tasks[0]["state"], "paused");
    assert_eq!(tasks[0]["error"], "Routing failed. Choose a member or try again.");
    assert_eq!(messages.last().unwrap()["author"]["kind"], "coordinator");
    let (tasks, _, _) = route(Ok(r#"{"idle":true}"#.into()), "@Bob what do you think").await;
    assert_eq!(tasks[0]["ownerAgentId"], "a2", "an idle answer still goes to the member the text names");
}

#[tokio::test(flavor = "multi_thread")]
async fn wake_gives_an_owned_task_to_its_owner_and_interrupt_cancels_it() {
    let (_folder, host) = new_host().await;
    let log = Arc::new(Log::default());
    codebot_agent_host::channels::set_hooks(&host, Arc::new(Hooks(Arc::clone(&log))));
    set_dispatch_hooks(&host, Arc::new(Dispatch::default()));
    let log2 = Arc::clone(&log);
    host.run(move |host| async move {
        let channels = store(&host);
        let draft = json!({ "name": "c", "title": "", "instructions": "", "members": [{ "agentId": "a1" }, { "agentId": "a2" }], "leadAgentId": "a1" });
        let channel = channels.create("c1", &draft);
        let message = codebot_agent_host::channels::commands::message(&host, "c1", Some("t1"), json!({ "kind": "member", "id": "p1", "name": "Pat" }), "do it", Some("m1".into()), None);
        let task = json!({
            "id": "t1", "channelId": "c1", "parentTaskId": null, "rootTaskId": "t1", "ownerAgentId": "a1", "requestMessageId": "m1",
            "instruction": "do it", "attachmentDraftIds": [], "expectedResult": "x", "sourceMessageIds": ["m1"], "dependencies": [],
            "resources": [], "state": "queued", "revision": 0, "assignmentCount": 0, "error": null
        });
        channels.update(&channel, ChannelChange { messages: vec![message], tasks: vec![task], ..ChannelChange::default() }, None).unwrap();
        dispatch::wake(&host, Some("c1")).unwrap();
        dispatch::idle(&host).await;
        let assignments = channels.assignments("c1").unwrap();
        assert_eq!(assignments.len(), 1, "{:?} {:?}", assignments, log2.0.lock().unwrap());
        assert_eq!(assignments[0]["state"], "starting");
        assert_eq!(assignments[0]["agentId"], "a1");
        let delivery_id = assignments[0]["deliveryId"].as_str().unwrap().to_string();
        assert!(log2.0.lock().unwrap().contains(&json!(["schedule", "a1"])));
        let tasks = channels.tasks("c1").unwrap();
        interrupt_tasks(&host, "c1", &tasks, false).await.unwrap();
        let after = channels.assignments("c1").unwrap();
        assert_eq!(after[0]["state"], "interrupted");
        assert!(host.mailbox().with(|m| m.queued_delivery_ids("a1")).iter().all(|id| *id != delivery_id));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_a_turn_completes_its_assignment() {
    let (_folder, host) = new_host().await;
    let log = Arc::new(Log::default());
    codebot_agent_host::channels::set_hooks(&host, Arc::new(Hooks(Arc::clone(&log))));
    let hooks = Arc::new(Dispatch { busy: true, ..Dispatch::default() });
    set_dispatch_hooks(&host, hooks.clone());
    host.run(|host| async move {
        let channels = store(&host);
        let draft = json!({ "name": "c", "title": "", "instructions": "", "members": [{ "agentId": "a1" }], "leadAgentId": "a1" });
        let channel = channels.create("c1", &draft);
        let mut task = unowned_task("do it");
        task["ownerAgentId"] = json!("a1");
        task["state"] = json!("running");
        let assignment = json!({
            "id": "as1", "channelId": "c1", "taskId": "t1", "agentId": "a1", "taskRevision": 0, "requestMessageId": "m1", "resources": [],
            "pendingRevision": null, "pendingOutcome": null, "awaitedTaskIds": [], "throughSequence": 0, "summaryVersion": 0,
            "deliveryId": null, "turnId": "turn-1", "state": "running"
        });
        let mut answer = codebot_agent_host::channels::commands::message(&host, "c1", Some("t1"), json!({ "kind": "agent", "id": "a1", "name": "Ada" }), "done", Some("m2".into()), None);
        answer["message"]["author"] = json!("assistant");
        answer["message"]["turnId"] = json!("turn-1");
        channels.update(&channel, ChannelChange { messages: vec![answer], tasks: vec![task], assignments: vec![assignment], ..ChannelChange::default() }, None).unwrap();
        let thread_id = channels.context("c1", "a1").unwrap().thread_id;
        // A turn of another thread does not touch the assignment; the turn of the channel's thread completes it.
        let other = json!({ "type": "turn-completed", "agentId": "a1", "threadId": "elsewhere", "turnId": "turn-1", "status": "completed" });
        assert!(!codebot_agent_host::channels::events::event(&host, &other));
        let ended = json!({ "type": "turn-completed", "agentId": "a1", "threadId": thread_id, "turnId": "turn-1", "status": "completed" });
        assert!(codebot_agent_host::channels::events::event(&host, &ended));
        for _ in 0..50 {
            if channels.assignments("c1").unwrap()[0]["state"] == "completed" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(channels.assignments("c1").unwrap()[0]["state"], "completed");
        assert_eq!(channels.task("c1", "t1").unwrap().unwrap()["state"], "completed");
    })
    .await
    .unwrap();
}
