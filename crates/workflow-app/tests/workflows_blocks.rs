//! One run through every block that does something: the manual trigger, prompt, asset, model, condition (both ways),
//! agent, image, approval and the outputs (notification, post in a channel, file), with fake services.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::{AgentService, AppServices, ServiceError};
use codebot_db::endpoints::MainDb;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::workflows::{Workflows, WorkflowsConfig};
use serde_json::{Value, json};

/// The calls that reached the services, as `(method, input)`.
#[derive(Default)]
struct Fake(Arc<Mutex<Vec<(&'static str, Value)>>>);

impl Fake {
    fn note(&self, call: &'static str, input: Value) {
        self.0.lock().unwrap().push((call, input));
    }
}

#[async_trait]
impl AgentService for Fake {
    async fn choose_workflow_model(&self, _request: Value) -> Result<Value, ServiceError> {
        Ok(json!({ "provider": "codex", "model": "m", "effort": "low" }))
    }

    async fn generate_workflow_text(&self, request: Value) -> Result<String, ServiceError> {
        let prompt = request["prompt"].as_str().unwrap_or_default().to_owned();
        self.note("text", request);
        Ok(if prompt.contains("Is it good") { "yes".to_owned() } else { "Model answer".to_owned() })
    }

    async fn generate_workflow_media(&self, request: Value) -> Result<String, ServiceError> {
        self.note("media", request);
        Ok("picture-1".to_owned())
    }

    async fn enqueue_routine_handoff(&self, input: Value) -> Result<String, ServiceError> {
        self.note("handoff", input);
        Ok("handoff-1".to_owned())
    }

    async fn workflow_delivery(&self, _delivery_id: &str) -> Option<Value> {
        Some(json!({ "status": "completed", "turnId": "turn-1", "error": null }))
    }

    async fn turn_answer(&self, _agent_id: &str, _turn_id: &str) -> Result<Option<String>, ServiceError> {
        Ok(Some("Agent answer".to_owned()))
    }

    async fn post_workflow_channel_note(&self, input: Value) -> Result<String, ServiceError> {
        self.note("post", input);
        Ok("posted".to_owned())
    }

    fn emit_event(&self, _event: Value, _member_id: Option<&str>) -> bool {
        true
    }
}

struct HomeFile(std::path::PathBuf);

impl Drop for HomeFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_block_runs() {
    let temp = tempfile::tempdir().unwrap();
    let data = std::fs::canonicalize(temp.path()).unwrap().join("user-data");
    std::fs::create_dir_all(&data).unwrap();
    // A File output writes only below the home folder.
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("a home folder"));
    let folder = HomeFile(home.join(format!("codebot-test-blocks-{}", std::process::id())));
    std::fs::create_dir_all(&folder.0).unwrap();
    let file = std::fs::canonicalize(&folder.0).unwrap().join("out.txt");

    let db = Arc::new(MainDb::new(Some(data.clone())));
    db.call("db:init", &json!({ "userData": data, "appVersion": "0.80.0" })).unwrap();
    let fake = Fake::default();
    let calls = Arc::clone(&fake.0);
    let services = AppServices::not_ready();
    services.install_agents(Arc::new(fake));
    let workflows = Workflows::new(WorkflowsConfig {
        db: Database::new(Arc::clone(&db), data, None),
        services: services.clone(),
        emit: Arc::new(|_, _| {}),
    });
    workflows.start();
    let noticed = Arc::clone(&calls);
    workflows.notices().subscribe(move |_, args| noticed.lock().unwrap().push(("notice", args.clone()))).keep();

    let node = |id: &str, kind: &str, fields: Value| json!({ "id": id, "kind": kind, "at": { "x": 0, "y": 0 }, "fields": fields });
    let edge = |from: &str, to: &str, branch: Option<&str>| {
        let mut edge = json!({ "id": format!("{from}-{to}"), "from": from, "to": to, "type": "text" });
        if let Some(branch) = branch {
            edge["branch"] = json!(branch);
        }
        edge
    };
    let graph = json!({
        "nodes": [
            node("start", "trigger", json!({ "trigger": "manual" })),
            node("words", "prompt", json!({ "text": "Say something" })),
            node("asset", "asset", json!({ "fileId": "file-1" })),
            node("llm", "llm", json!({ "prompt": "Answer" })),
            node("check", "condition", json!({ "rule": "Is it good?" })),
            node("agent", "agent", json!({ "agentId": "a1", "task": "Do it" })),
            node("no", "output", json!({ "target": "notify" })),
            node("ask", "approval", json!({ "question": "Send it?" })),
            node("notify", "output", json!({ "target": "notify" })),
            node("post", "output", json!({ "target": "chat-channel", "channelId": "c1" })),
            node("save", "output", json!({ "target": "file", "path": file.to_string_lossy() })),
            node("draw", "image", json!({ "media": "image", "model": "gpt-image", "prompt": "A cat" })),
            node("note", "note", json!({ "text": "A note" })),
        ],
        "edges": [
            edge("start", "llm", None), edge("words", "llm", None), edge("llm", "check", None),
            edge("check", "agent", Some("yes")), edge("check", "no", Some("no")), edge("agent", "ask", None),
            edge("ask", "notify", None), edge("ask", "post", None), edge("ask", "save", None),
            edge("words", "draw", None),
        ],
        "strokes": [],
    });
    let made = workflows.create(json!({ "title": "Blocks", "graph": graph })).await.unwrap();
    let id = made["summary"]["id"].as_str().unwrap().to_owned();
    let run = workflows.start_run(json!({ "workflowId": id, "requestId": "r1" }), Some("Go".into())).await.unwrap();
    let run_id = run["run"]["id"].as_str().unwrap().to_owned();

    let mut detail = Value::Null;
    let mut decided = false;
    for _ in 0..600 {
        // The agent's turn ends.
        services.agent_events().publish("event", &json!([{ "type": "turn-completed" }]));
        detail = workflows.run(run_id.clone()).await.unwrap();
        let steps = detail["steps"].as_array().cloned().unwrap_or_default();
        if !decided && let Some(step) = steps.iter().find(|step| step["status"] == "approval") {
            workflows.decide(json!({ "stepId": step["id"], "approved": true })).await.unwrap();
            decided = true;
        }
        if ["done", "failed", "stopped"].iter().any(|end| detail["run"]["status"] == *end) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(detail["run"]["status"], "done", "{detail}");
    let status = |node: &str| {
        detail["steps"].as_array().unwrap().iter().find(|step| step["nodeId"] == node).map(|step| step["status"].clone())
    };
    for step in ["llm", "check", "agent", "ask", "notify", "post", "save", "draw"] {
        assert_eq!(status(step), Some(json!("done")), "{step}: {detail}");
    }
    assert_ne!(status("no"), Some(json!("done")), "the other way of the condition ran: {detail}");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "Agent answer\n");
    let calls = calls.lock().unwrap();
    let count = |name: &str| calls.iter().filter(|call| call.0 == name).count();
    assert_eq!((count("handoff"), count("post"), count("media")), (1, 1, 1), "{calls:?}");
    assert!(calls.iter().any(|call| call.0 == "notice" && call.1.to_string().contains("Agent answer")), "a notification: {calls:?}");
}
