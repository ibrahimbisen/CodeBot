//! Integration tests against the fake CLIs: conversation, interrupt, abandon, crash and restart,
//! external process kill, stop cleanup, history paging, and ACP.
use std::time::Duration;

use codebot_providers::acp::{AcpClient, AcpConfig, AcpEvent};
use codebot_providers::codex::{ClientError, CodexClient, CodexConfig, Event};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

const FAKE_CODEX: &str = env!("CARGO_BIN_EXE_fake-codex");
const FAKE_ACP: &str = env!("CARGO_BIN_EXE_fake-acp");
const WAIT: Duration = Duration::from_secs(10);

fn codex(env: &[(&str, &str)]) -> (CodexClient, UnboundedReceiver<Event>) {
    let mut config = CodexConfig::new(FAKE_CODEX);
    config.extra_env = env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    config.stop_grace = Duration::from_millis(300);
    CodexClient::new(config)
}

async fn next(events: &mut UnboundedReceiver<Event>) -> Event {
    loop {
        match tokio::time::timeout(WAIT, events.recv()).await.expect("event timeout").expect("closed") {
            Event::Diagnostic(_) => continue,
            other => return other,
        }
    }
}

fn method_of(event: &Event) -> String {
    match event {
        Event::Notification { method, .. } | Event::Request { method, .. } => method.clone(),
        Event::Exit { .. } => "exit".into(),
        Event::Diagnostic(_) => "diagnostic".into(),
    }
}

async fn start_thread(client: &CodexClient) -> String {
    client.initialize("test", "0").await.unwrap();
    let thread = client.request("thread/start", json!({})).await.unwrap();
    thread["thread"]["id"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn conversation_with_approval_and_models() {
    let (client, mut events) = codex(&[]);
    client.start().unwrap();
    let thread = start_thread(&client).await;
    assert_eq!(client.model_list().await.unwrap().len(), 2);
    client.request("turn/start", json!({ "threadId": thread, "input": [{ "type": "text", "text": "approve" }] })).await.unwrap();
    assert_eq!(method_of(&next(&mut events).await), "turn/started");
    let Event::Request { id, method, .. } = next(&mut events).await else { panic!("expected request") };
    assert_eq!(method, "item/commandExecution/requestApproval");
    client.respond(&id, json!({ "decision": "accept" })).unwrap();
    assert_eq!(method_of(&next(&mut events).await), "item/agentMessage/delta");
    assert_eq!(method_of(&next(&mut events).await), "turn/completed");
    client.stop().await;
    assert!(!client.running());
}

#[tokio::test]
async fn interrupt_completes_turn() {
    let (client, mut events) = codex(&[]);
    client.start().unwrap();
    let thread = start_thread(&client).await;
    let turn = client.request("turn/start", json!({ "threadId": thread, "input": [{ "type": "text", "text": "hang" }] })).await.unwrap();
    client.request("turn/interrupt", json!({ "threadId": thread, "turnId": turn["turn"]["id"] })).await.unwrap();
    assert_eq!(method_of(&next(&mut events).await), "turn/started");
    let Event::Notification { params, .. } = next(&mut events).await else { panic!() };
    assert_eq!(params["turn"]["status"], "interrupted");
    client.stop().await;
}

#[tokio::test]
async fn unanswered_interrupt_abandons_turn() {
    let (client, mut events) = codex(&[("FAKE_NO_INTERRUPT", "1")]);
    client.start().unwrap();
    let thread = start_thread(&client).await;
    let turn = client.request("turn/start", json!({ "threadId": thread, "input": [{ "type": "text", "text": "hang" }] })).await.unwrap();
    client.request("turn/interrupt", json!({ "threadId": thread, "turnId": turn["turn"]["id"] })).await.unwrap();
    assert_eq!(method_of(&next(&mut events).await), "turn/started");
    let Event::Notification { method, params } = next(&mut events).await else { panic!() };
    assert_eq!((method.as_str(), params["turn"]["status"].as_str()), ("turn/completed", Some("interrupted")));
    // The app adapter resends the turn context on this mark, as the TS client does.
    assert_eq!(params["codebotAbandoned"], true);
    let busy = client.request("turn/start", json!({ "threadId": thread, "input": [] })).await;
    assert!(matches!(busy, Err(ClientError::SessionBusy)));
    client.stop().await;
}

#[tokio::test]
async fn crash_is_explained_redacted_and_restart_works() {
    let (client, mut events) = codex(&[("FAKE_CRASH_ON", "model/list")]);
    client.start().unwrap();
    start_thread(&client).await;
    let error = client.request("model/list", json!({})).await.unwrap_err();
    let ClientError::Rpc(codebot_providers::rpc::RpcError::ProcessExit { message, detail }) = error else {
        panic!("expected process exit, got {error:?}")
    };
    assert_eq!(message, "Codex App Server exited with code 101.");
    let detail = detail.unwrap();
    assert!(detail.contains("panicked at") && detail.contains("[redacted]") && !detail.contains("secretsecret"), "{detail}");
    let Event::Exit { message, .. } = next(&mut events).await else { panic!("expected exit event") };
    assert!(message.contains("101"));
    assert!(!client.running());
    // Restart: a new process serves requests again.
    client.start().unwrap();
    let thread = start_thread(&client).await;
    assert_eq!(thread, "thr_1");
    client.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn external_kill_reports_signal() {
    let (client, mut events) = codex(&[]);
    client.start().unwrap();
    start_thread(&client).await;
    let pid = client.pid().unwrap();
    std::process::Command::new("kill").args(["-9", &pid.to_string()]).status().unwrap();
    let Event::Exit { message, .. } = next(&mut events).await else { panic!("expected exit") };
    assert_eq!(message, "Codex App Server exited with signal 9.");
    assert!(client.request("model/list", json!({})).await.is_err());
    client.start().unwrap();
    start_thread(&client).await;
    client.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stop_ends_the_process() {
    let (client, _events) = codex(&[]);
    client.start().unwrap();
    start_thread(&client).await;
    let pid = client.pid().unwrap();
    client.stop().await;
    let alive = std::process::Command::new("kill").args(["-0", &pid.to_string()]).status().unwrap().success();
    assert!(!alive, "process {pid} survived stop");
}

#[tokio::test]
async fn missing_executable_is_a_clean_error() {
    let (client, _events) = CodexClient::new(CodexConfig::new("/definitely/not/codex"));
    assert!(matches!(client.start(), Err(ClientError::NotRunning(_))));
}

#[tokio::test]
async fn history_pages_in_order() {
    let (client, _events) = codex(&[]);
    client.start().unwrap();
    let thread = start_thread(&client).await;
    let mut seen = Vec::new();
    client.read_history(&thread, true, &|_| false, &mut |fragment| { seen.push(fragment.turn_id); true }).await.unwrap();
    assert_eq!(seen, ["t2", "t1"]);
    client.stop().await;
}

#[tokio::test]
async fn resume_sends_exclude_turns() {
    let log = std::env::temp_dir().join(format!("wp3-resume-{}.log", std::process::id()));
    let (client, _events) = codex(&[("FAKE_LOG", log.to_str().unwrap())]);
    client.start().unwrap();
    start_thread(&client).await;
    client.request("thread/resume", json!({ "threadId": "thr_1", "memoryContext": "x" })).await.unwrap();
    client.stop().await;
    let text = std::fs::read_to_string(&log).unwrap();
    let resume: Value = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|v| v["method"] == "thread/resume").unwrap();
    assert_eq!(resume["params"], json!({ "threadId": "thr_1", "excludeTurns": true }));
    let _ = std::fs::remove_file(log);
}

fn acp(env: &[(&str, &str)]) -> (AcpClient, UnboundedReceiver<AcpEvent>) {
    AcpClient::new(AcpConfig {
        executable: FAKE_ACP.into(),
        args: vec![],
        extra_env: env.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
        label: "Fake ACP agent".into(),
        request_timeout: WAIT,
        prepared: None,
    })
}

async fn next_acp(events: &mut UnboundedReceiver<AcpEvent>) -> AcpEvent {
    loop {
        match tokio::time::timeout(WAIT, events.recv()).await.expect("event timeout").expect("closed") {
            AcpEvent::Diagnostic(_) => continue,
            other => return other,
        }
    }
}

#[tokio::test]
async fn acp_prompt_permission_cancel_and_load() {
    let (client, mut events) = acp(&[]);
    client.start().unwrap();
    client.initialize("test", "0").await.unwrap();
    let session = client.new_session(".", json!([])).await.unwrap();
    let c = client.clone();
    let s = session.clone();
    let prompt = tokio::spawn(async move { c.prompt(&s, "permission", WAIT).await });
    let AcpEvent::Request { id, method, .. } = next_acp(&mut events).await else { panic!() };
    assert_eq!(method, "session/request_permission");
    client.answer_permission(id, Some("allow")).unwrap();
    assert!(matches!(next_acp(&mut events).await, AcpEvent::Update { .. }));
    assert_eq!(prompt.await.unwrap().unwrap(), "end_turn");

    let c = client.clone();
    let s = session.clone();
    let hang = tokio::spawn(async move { c.prompt(&s, "hang", WAIT).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    client.cancel(&session).unwrap();
    assert_eq!(hang.await.unwrap().unwrap(), "cancelled");

    client.load_session(&session, ".", json!([])).await.unwrap();
    let AcpEvent::Update { update, .. } = next_acp(&mut events).await else { panic!() };
    assert_eq!(update["sessionUpdate"], "user_message_chunk");
    client.stop().await;
}

#[tokio::test]
async fn everything_that_codex_wrote_before_its_end_arrives() {
    let (client, mut events) = codex(&[("FAKE_CRASH_ON", "model/list"), ("FAKE_LAST_NOTES", "400")]);
    client.start().unwrap();
    start_thread(&client).await;
    client.request("model/list", json!({})).await.unwrap_err();
    for index in 0..400 {
        let Event::Notification { params, .. } = next(&mut events).await else { panic!("the end came before note {index}") };
        assert_eq!(params["delta"], index.to_string());
    }
    assert_eq!(method_of(&next(&mut events).await), "exit");
}

#[tokio::test]
async fn acp_crash_then_restart() {
    let (client, mut events) = acp(&[("FAKE_CRASH_ON", "session/new")]);
    client.start().unwrap();
    client.initialize("test", "0").await.unwrap();
    assert!(client.new_session(".", json!([])).await.is_err());
    let AcpEvent::Exit { message, detail } = next_acp(&mut events).await else { panic!() };
    assert!(message.contains("101"));
    assert_eq!(detail.as_deref(), Some("fatal: fake acp crashed"));
    let refused = client.new_session(".", json!([])).await.unwrap_err().to_string();
    assert!(refused.starts_with("ACP client is not running. Fake ACP agent exited with code 101."), "{refused}");
    assert!(refused.ends_with("fatal: fake acp crashed"), "{refused}");
    client.start().unwrap();
    client.initialize("test", "0").await.unwrap();
    client.stop().await;
}
