//! The log of an ended CLI process. A file of its own: the test sets the log of its thread, and a test on another thread
//! without a log would switch the lines off.
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use support::World;

fn tasks(tasks: Value) -> Value {
    json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
}

/// The system can kill the CLI (low memory). The log names the signal and how many subagents went with it, and the agent
/// hears how to resume them.
#[tokio::test(flavor = "current_thread")]
async fn a_killed_process_is_logged_and_its_subagents_are_named() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let mut world = World::new();
    let thread = world.start(json!({})).await;
    let task = json!({"task_id": "task_1", "task_type": "local_agent", "description": "Read the private notes"});
    world.play(&thread, json!([tasks(json!([task])), {"end": true}])).await;
    world.notified("turn/completed").await;

    let pid = world.log()[0]["pid"].to_string();
    assert!(std::process::Command::new("kill").args(["-KILL", &pid]).status().expect("kill").success());
    world.until("ended", || !world.runs(&thread)).await;
    world.client.wake_after_lost_work(&thread).await.expect("wakes");
    world.notified("turn/completed").await;

    let note = world.users()[1]["message"]["content"].as_str().expect("a note").to_string();
    assert!(note.contains("resume it with SendMessage to 'task_1'"), "{note}");
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let line = text.lines().find(|line| line.contains("with background work ends")).unwrap_or_else(|| panic!("{text}"));
    assert!(line.contains("SIGKILL") && line.contains("subagents=1") && !line.contains("private notes"), "{line}");
}

#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
