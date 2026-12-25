//! The raw pipe keeps line order both ways and reports the exit after the last line.
use std::time::Duration;

use codebot_providers::codex::is_turn_context_block;
use codebot_providers::pipe::{PipeClient, PipeEvent};

const FAKE_ACP: &str = env!("CARGO_BIN_EXE_fake-acp");

async fn next(events: &mut tokio::sync::mpsc::UnboundedReceiver<PipeEvent>) -> PipeEvent {
    tokio::time::timeout(Duration::from_secs(10), events.recv()).await.expect("timeout").expect("closed")
}

#[tokio::test]
async fn lines_flow_and_crash_is_reported_after_output() {
    let (client, mut events) = PipeClient::start(FAKE_ACP.into(), vec![], vec![], "Fake ACP".into(), None).unwrap();
    client.write(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.into());
    client.write(r#"{"jsonrpc":"2.0","id":2,"method":"session/new","params":{}}"#.into());
    let mut ids = vec![];
    while ids.len() < 2 {
        if let PipeEvent::Line(line) = next(&mut events).await {
            ids.push(serde_json::from_str::<serde_json::Value>(&line).unwrap()["id"].as_i64().unwrap());
        }
    }
    assert_eq!(ids, [1, 2]);
    client.stop().await;
    loop {
        if matches!(next(&mut events).await, PipeEvent::Exit { .. }) {
            break;
        }
    }
}

#[tokio::test]
async fn crash_detail_comes_with_the_exit() {
    let (client, mut events) =
        PipeClient::start(FAKE_ACP.into(), vec![], vec![("FAKE_CRASH_ON".into(), "initialize".into())], "Fake ACP".into(), None).unwrap();
    client.write(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.into());
    loop {
        if let PipeEvent::Exit { code, .. } = next(&mut events).await {
            assert_eq!(code, Some(101));
            break;
        }
    }
}

#[test]
fn turn_context_blocks_are_recognised() {
    assert!(is_turn_context_block("<codebot_steer>\nx"));
    assert!(!is_turn_context_block("<codebot_steer>x"));
    assert!(!is_turn_context_block("hello"));
}

#[cfg_attr(windows, ignore = "the test runs a shell script")]
#[tokio::test]
async fn prepared_command_runs_as_given() {
    // The app wraps the CLI (sandbox, launcher) and passes the final command: here `env <cli>`.
    let (client, mut events) =
        PipeClient::start("/usr/bin/env".into(), vec![FAKE_ACP.into()], vec![], "Fake ACP".into(), Some(false)).unwrap();
    client.write(r#"{"jsonrpc":"2.0","id":7,"method":"initialize","params":{}}"#.into());
    loop {
        if let PipeEvent::Line(line) = next(&mut events).await {
            assert_eq!(serde_json::from_str::<serde_json::Value>(&line).unwrap()["id"], 7);
            break;
        }
    }
    client.stop().await;
}
