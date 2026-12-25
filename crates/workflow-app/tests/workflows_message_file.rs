//! The Message trigger and the File output: a message to an agent or a channel starts a run, and the File output
//! writes the text of the run to its path.
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::workflows::{Workflows, WorkflowsConfig};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn make(root: &Path, services: &AppServices) -> Arc<Workflows> {
    let db = Arc::new(MainDb::new(Some(root.join("user-data"))));
    db.call("db:init", &json!({ "userData": root.join("user-data"), "appVersion": "0.80.0" })).expect("db:init");
    let workflows = Workflows::new(WorkflowsConfig {
        db: Database::new(db, root.join("user-data"), Some("0.80.0".to_owned())),
        services: services.clone(),
        emit: Arc::new(|_, _| {}),
    });
    workflows.set_timezone(Arc::new(|| "UTC".to_owned()));
    workflows
}

fn graph(trigger: Value, path: &str) -> Value {
    json!({
        "nodes": [
            { "id": "t", "kind": "trigger", "at": { "x": 0, "y": 0 }, "fields": trigger },
            { "id": "o", "kind": "output", "at": { "x": 1, "y": 0 }, "fields": { "target": "file", "path": path } },
        ],
        "edges": [{ "id": "e", "from": "t", "to": "o", "type": "text" }],
        "strokes": [],
    })
}

/// A folder in the home folder (the only place a File output may write to) that goes away when the test ends.
struct HomeFolder(std::path::PathBuf);

impl HomeFolder {
    fn new() -> Self {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).expect("a home folder");
        static NUMBER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let number = NUMBER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = Path::new(&home).join(format!("codebot-test-message-file-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("the test folder");
        Self(std::fs::canonicalize(folder).expect("the real folder"))
    }
}

impl Drop for HomeFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn wait_for(path: &Path) -> String {
    for _ in 0..100 {
        if let Ok(text) = std::fs::read_to_string(path) {
            return text;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{} was not written", path.display());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_starts_a_run_that_writes_a_file() {
    let temp = tempfile::tempdir().expect("a temporary folder");
    let root = std::fs::canonicalize(temp.path()).expect("the real folder");
    std::fs::create_dir_all(root.join("user-data")).expect("the data folder");
    let services = AppServices::not_ready();
    let workflows = make(&root, &services);
    workflows.start();

    let out = HomeFolder::new();
    let by_agent = out.0.join("out").join("agent.txt");
    let by_channel = out.0.join("out").join("channel.txt");
    let wrong_words = out.0.join("out").join("words.txt");
    let relative = out.0.join("out").join("relative.txt");
    for (title, trigger, path) in [
        ("agent", json!({ "trigger": "message", "agentId": "a1" }), by_agent.to_string_lossy().into_owned()),
        ("channel", json!({ "trigger": "message", "channelId": "c1", "text": "DEPLOY" }), by_channel.to_string_lossy().into_owned()),
        ("words", json!({ "trigger": "message", "agentId": "a1", "text": "invoice" }), wrong_words.to_string_lossy().into_owned()),
        ("other", json!({ "trigger": "message", "agentId": "a2" }), relative.to_string_lossy().into_owned()),
    ] {
        workflows.create(json!({ "title": title, "graph": graph(trigger, &path) })).await.expect("created");
    }

    services
        .agent_events()
        .publish("message-received", &json!([{ "agentIds": ["a1"], "channelId": null, "messageId": "m1", "text": "Hello there" }]));
    assert_eq!(wait_for(&by_agent).await, "Hello there\n");

    services.agent_events().publish(
        "message-received",
        &json!([{ "agentIds": [], "channelId": "c1", "messageId": "m2", "text": "Please deploy now" }]),
    );
    assert_eq!(wait_for(&by_channel).await, "Please deploy now\n");

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!wrong_words.exists(), "the words of the trigger are not in the message");
    assert!(!relative.exists(), "another agent");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_path_fails_the_step() {
    let temp = tempfile::tempdir().expect("a temporary folder");
    let root = std::fs::canonicalize(temp.path()).expect("the real folder");
    std::fs::create_dir_all(root.join("user-data")).expect("the data folder");
    let services = AppServices::not_ready();
    let workflows = make(&root, &services);
    let created = workflows
        .create(json!({ "title": "w", "graph": graph(json!({ "trigger": "manual" }), "relative/out.txt") }))
        .await
        .expect("created");
    let id = created["summary"]["id"].as_str().expect("an id").to_owned();
    let run = workflows.start_run(json!({ "workflowId": id, "requestId": "r1" }), Some("text".into())).await.expect("a run");
    assert_eq!(run["run"]["status"], "failed", "{run}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_made_by_a_run_of_the_workflow_does_not_start_it_again() {
    let temp = tempfile::tempdir().expect("a temporary folder");
    let root = std::fs::canonicalize(temp.path()).expect("the real folder");
    std::fs::create_dir_all(root.join("user-data")).expect("the data folder");
    let services = AppServices::not_ready();
    let workflows = make(&root, &services);
    workflows.start();
    let out = HomeFolder::new();
    let (own, other) = (out.0.join("own.txt"), out.0.join("other.txt"));
    let trigger = json!({ "trigger": "message", "agentId": "a1" });
    let created = workflows.create(json!({ "title": "loop", "graph": graph(trigger.clone(), &own.to_string_lossy()) })).await.expect("created");
    let loop_id = created["summary"]["id"].as_str().expect("an id").to_owned();
    let created = workflows.create(json!({ "title": "other", "graph": graph(trigger, &other.to_string_lossy()) })).await.expect("created");
    let other_id = created["summary"]["id"].as_str().expect("an id").to_owned();
    let send = |id: &str, origin: Value| {
        services
            .agent_events()
            .publish("message-received", &json!([{ "agentIds": ["a1"], "channelId": null, "messageId": id, "text": "hi", "origin": origin }]));
    };
    // Made by a run of "loop": "loop" is not started, "other" is.
    send("m1", json!({ "workflowId": loop_id, "runId": "r1" }));
    assert_eq!(wait_for(&other).await, "hi\n");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!own.exists(), "a workflow is not started by its own message");
    // Made by a run that "other" started from that message: "loop" is not in the line, but "other" is.
    std::fs::remove_file(&other).expect("the file");
    // The run of "other" has a lineage of the loop workflow, so a message of that run does not start "loop" either.
    let runs = workflows.runs_page(json!({ "workflowId": other_id, "limit": 5 })).await.expect("runs");
    let run_id = runs["runs"][0]["run"]["id"].as_str().unwrap_or_else(|| panic!("a run in {runs}")).to_owned();
    send("m2", json!({ "workflowId": other_id, "runId": run_id }));
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!own.exists(), "a message that came through the workflow itself, by another workflow, does not start it");
    assert!(!other.exists());
    // A message of a person has no origin and starts both, as often as the person writes.
    for index in 0..5 {
        std::fs::remove_file(&own).ok();
        send(&format!("p{index}"), Value::Null);
        assert_eq!(wait_for(&own).await, "hi\n");
    }
}
