//! The log of an ended CLI process. A file of its own: the test sets the log of its thread, and a test on another thread
//! without a log would switch the lines off.
#![cfg(unix)]

mod support;

use serde_json::{Value, json};
use support::World;

fn tasks(tasks: Value) -> Value {
    json!({"type": "system", "subtype": "background_tasks_changed", "tasks": tasks})
}

/// The system can kill the CLI (low memory), and another program can end it (`pkill`). The log names the signal or the
/// exit code and how much background work went with it, and the agent hears what ended.
#[tokio::test(flavor = "current_thread")]
async fn a_process_that_something_else_ends_is_logged_and_its_work_is_named() {
    for during_turn in [false, true] {
        ended("-KILL", None, "terminated by signal SIGKILL", during_turn).await;
        ended("-TERM", None, "terminated by signal SIGTERM", during_turn).await;
        ended("-TERM", Some(143), "exited with code 143", during_turn).await;
        ended("-TERM", Some(0), "exited with code 0", during_turn).await;
    }
}

async fn ended(signal: &str, caught: Option<i32>, why: &str, during_turn: bool) {
    let case = format!("{signal} caught={caught:?} during_turn={during_turn}");
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt().with_ansi(false).with_writer(move || writer.clone()).finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let mut world = World::new();
    let thread = world.start(json!({"codebotAgentId": case})).await;
    let task = |id: &str, kind: &str| json!({"task_id": id, "task_type": kind, "description": "Read the private notes"});
    let running = tasks(json!([task("task_1", "local_agent"), task("task_2", "local_bash"), task("task_3", "monitor")]));
    let mut steps = caught.map(|code| vec![json!({"onTerm": code})]).unwrap_or_default();
    steps.push(running);
    // Without an end the turn still runs when the process goes. The request shows that the CLI came this far.
    let hook = json!({"subtype": "hook_callback", "callback_id": "codebot_external", "input": {"hook_event_name": "PreToolUse", "tool_name": "Read", "tool_input": {}}});
    steps.push(if during_turn { json!({"ask": hook, "id": "ready", "goOn": true}) } else { json!({"end": true}) });
    world.play(&thread, Value::Array(steps)).await;
    if during_turn {
        world.answer("ready").await;
    } else {
        world.notified("turn/completed").await;
    }

    let pid = world.log()[0]["pid"].to_string();
    assert!(std::process::Command::new("kill").args([signal, &pid]).status().expect("kill").success());
    world.until("ended", || !world.runs(&thread)).await;
    if during_turn {
        world.notified("turn/completed").await;
        world.say(&thread, "go on").await;
    } else {
        world.client.wake_after_lost_work(&thread).await.expect("wakes");
    }
    world.notified("turn/completed").await;

    let note = world.users()[1]["message"]["content"].to_string();
    assert!(note.contains("resume it with SendMessage to 'task_1'"), "{case}: {note}");
    assert!(note.contains("(task task_2)") && note.contains("(task task_3)"), "{case}: {note}");
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let line = text.lines().find(|line| line.contains("with background work ends")).unwrap_or_else(|| panic!("{case}: {text}"));
    assert!(line.contains(why) && line.contains("subagents=1") && line.contains("other_tasks=2"), "{case}: {line}");
    assert!(!line.contains("private notes"), "{case}: {line}");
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
