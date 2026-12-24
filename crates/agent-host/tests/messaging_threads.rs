mod support;

use codebot_app_services::agents::AgentService;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use support::{Prompts, host_with_fake_codex, lock};

const CONNECTION: &str = "connection-1";
const CHAT: &str = "-100200300";

struct App {
    agents: Arc<dyn AgentService>,
    agent_id: String,
    prompts: Prompts,
    activity: Arc<Mutex<Vec<Value>>>,
}

async fn open(folder: &Path) -> App {
    let (host, prompts) = host_with_fake_codex(folder);
    let services = host.services().clone();
    let activity: Arc<Mutex<Vec<Value>>> = Arc::default();
    let seen = Arc::clone(&activity);
    services
        .agent_events()
        .subscribe(move |name, args| {
            if name == "messaging-activity" {
                lock(&seen).push(args[0].clone());
            }
        })
        .keep();
    let agents = services.agents();
    let agent = agents
        .create_project_agent(json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" }))
        .await
        .expect("an agent");
    host.with_db(|db| {
        let now = "2026-12-01T00:00:00.000Z";
        let insert = json!({ "op": "insertConnection", "args": [CONNECTION, "telegram", CHAT, "Harbor team", now, now] });
        codebot_db::messaging::call(db, "q", &insert).unwrap();
    })
    .expect("the database");
    App { agents, agent_id: agent["id"].as_str().unwrap().to_owned(), prompts, activity }
}

impl App {
    async fn call(&self, name: &str, input: Value) -> Value {
        self.agents.messaging_threads(name, input).await.unwrap_or_else(|error| panic!("{name}: {}", error.message))
    }

    async fn receive(&self, author: &str, message_id: &str, text: &str) -> Value {
        let input = json!({
            "connectionId": CONNECTION, "agentId": self.agent_id, "platformChannelId": CHAT, "threadKey": "chain-1",
            "isDirect": false, "title": "Harbor team", "text": text, "sourcePaths": [],
            "origin": { "authorId": author, "authorName": "Maya", "platformMessageId": message_id },
            "idempotencyKey": format!("telegram:{CONNECTION}:{message_id}"),
        });
        self.call("receive", json!({ "input": input })).await
    }

    async fn activity(&self, kind: &str, message_id: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let found = lock(&self.activity)
                .iter()
                .find(|activity| activity["type"] == kind && activity["origin"]["platformMessageId"] == message_id)
                .cloned();
            if let Some(found) = found {
                return found;
            }
            assert!(Instant::now() < deadline, "no {kind} activity of message {message_id}: {:?}", lock(&self.activity));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_chat_app_message_reaches_the_agent_and_its_answer_goes_back() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let app = open(folder.path()).await;
    let queued = app.receive("42", "11", "When is the release?").await;
    assert_eq!(queued["status"], "queued", "{queued}");
    assert_eq!(queued["waiting"], false);
    assert_eq!(queued["link"]["agentId"], json!(app.agent_id));
    app.activity("started", "11").await;
    let finished = app.activity("finished", "11").await;
    assert_eq!((finished["status"].clone(), finished["answer"].clone()), (json!("completed"), json!("hello")), "{finished}");
    assert_eq!(finished["link"]["threadKey"], "chain-1");
    let prompt = lock(&app.prompts).first().cloned().unwrap_or_default();
    assert!(prompt.contains("Message from a Telegram user. This person is not the CodeBot user."), "{prompt}");
    assert!(prompt.contains("Author: Maya (Telegram user 42)") && prompt.contains("When is the release?"), "{prompt}");

    assert_eq!(app.receive("42", "11", "When is the release?").await["status"], "duplicate");
    assert_eq!(app.call("received", json!({ "key": format!("telegram:{CONNECTION}:11") })).await, true);
    assert_eq!(app.call("received", json!({ "key": "telegram:other" })).await, false);
    let again = app.receive("42", "12", "And the one after it?").await;
    assert_eq!(again["link"]["linkId"], queued["link"]["linkId"], "one conversation for one chat");
    app.activity("finished", "12").await;

    let own_chat = app.agents.read_conversation(&app.agent_id).await.expect("the own chat").to_string();
    assert!(!own_chat.contains("When is the release?") && !own_chat.contains("hello"), "{own_chat}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_author_stops_a_message_and_a_long_queue_answers_busy() {
    let folder = tempfile::tempdir().expect("a temp folder");
    let app = open(folder.path()).await;
    let link_id = app.receive("42", "21", "please hang").await["link"]["linkId"].clone();
    app.activity("started", "21").await;
    assert_eq!(app.call("isPending", json!({ "linkId": link_id, "platformMessageId": "21" })).await, true);
    assert_eq!(app.call("runningOrigin", json!({ "linkId": link_id })).await["platformMessageId"], "21");

    let second = app.receive("42", "22", "Second").await;
    assert_eq!((second["status"].clone(), second["waiting"].clone()), (json!("queued"), json!(true)));
    assert_eq!(app.receive("42", "23", "Third").await["status"], "busy");

    assert_eq!(app.call("stop", json!({ "linkId": link_id, "authorId": "77" })).await, false, "not the author");
    assert_eq!(app.call("stop", json!({ "linkId": link_id, "authorId": "42" })).await, true);
    app.activity("cancelled", "22").await;
    assert_eq!(app.activity("finished", "21").await["status"], "interrupted");
    let deadline = Instant::now() + Duration::from_secs(10);
    while app.call("isPending", json!({ "linkId": link_id, "platformMessageId": "21" })).await == true {
        assert!(Instant::now() < deadline, "the stopped message is still open");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(app.receive("42", "24", "Again").await["status"], "queued");
    app.activity("finished", "24").await;
}
