#![cfg(unix)]

use async_trait::async_trait;
use codebot_claude::agent::{AgentEvent, BACKGROUND_RESULT_METHOD, ClaudeAgentClient, ClaudeCli, ClaudeHost, CliSource};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedReceiver;

struct Host;

#[async_trait]
impl ClaudeHost for Host {
    fn process_environment(&self) -> Vec<(String, String)> {
        std::env::vars().filter(|(name, _)| !name.starts_with("CLAUDECODE") && !name.starts_with("CLAUDE_CODE")).collect()
    }
}

struct Chat {
    client: ClaudeAgentClient,
    events: UnboundedReceiver<AgentEvent>,
    folder: PathBuf,
}

impl Chat {
    async fn next(&mut self, method: &str, thread: &str) -> Value {
        let wanted = async {
            while let Some(event) = self.events.recv().await {
                if let AgentEvent::Notification { method: got, params } = event {
                    println!("{got} {}", params.to_string().chars().take(300).collect::<String>());
                    if got == method && params["threadId"] == thread {
                        return params;
                    }
                }
            }
            panic!("no {method}")
        };
        tokio::time::timeout(Duration::from_secs(240), wanted).await.expect(method)
    }

    async fn ask(&mut self, thread: &str, turn: &str, text: &str) -> String {
        let input = json!([{ "type": "text", "text": text }]);
        self.client.request("turn/start", json!({ "threadId": thread, "clientTurnId": turn, "input": input }), None).await.expect("turn/start");
        loop {
            let item = self.next("item/completed", thread).await;
            if item["item"]["id"] == format!("{turn}:assistant") {
                self.next("turn/completed", thread).await;
                return item["item"]["text"].as_str().unwrap_or_default().to_string();
            }
        }
    }

    async fn start(&self, fork: Option<Value>) -> (String, bool) {
        let mut params = json!({ "cwd": self.folder, "model": "haiku" });
        if let Some(fork) = fork {
            params["forkFrom"] = fork;
        }
        let answer = self.client.request("thread/start", params, None).await.expect("thread/start");
        (answer["thread"]["id"].as_str().unwrap().to_string(), answer["forked"] == true)
    }
}

fn uuid(last: u32) -> String {
    let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    format!("{:08x}-0000-4000-8000-{:012x}", time as u32, last)
}

fn chat(folder: &Path) -> Chat {
    let executable = std::env::var("CODEBOT_REAL_CLAUDE").expect("CODEBOT_REAL_CLAUDE is the path of the Claude CLI");
    let version = std::env::var("CODEBOT_REAL_CLAUDE_VERSION").unwrap_or_else(|_| "2.1.358".into());
    let cli = ClaudeCli { executable, version, source: CliSource::Managed, ..ClaudeCli::default() };
    let (client, events) = ClaudeAgentClient::new(Arc::new(Host), cli);
    client.start();
    Chat { client, events, folder: folder.to_path_buf() }
}

const ASK: &str = "Which code words did I tell you in this chat? Answer only with the words.";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "runs the real Claude CLI"]
async fn going_back_leaves_out_the_later_messages() {
    let folder = tempfile::tempdir().unwrap();
    let mut chat = chat(&folder.path().canonicalize().unwrap());
    let (first, forked) = chat.start(None).await;
    assert!(!forked);
    let ids: Vec<String> = (1..=5).map(uuid).collect();
    for (id, word) in ids.iter().zip(["APPLE", "BANANA", "CHERRY"]) {
        chat.ask(&first, id, &format!("Code word: {word}. Answer only OK.")).await;
    }
    let state = chat.client.request("codebot/session/detach", json!({ "threadId": first }), None).await.unwrap();
    assert_eq!(state["tasks"], 0);
    let (second, forked) = chat.start(Some(json!({ "threadId": first, "beforeIds": [ids[1], ids[2]] }))).await;
    assert!(forked);
    let words = chat.ask(&second, &ids[3], ASK).await.to_uppercase();
    println!("after going back: {words}");
    assert!(words.contains("APPLE") && !words.contains("BANANA") && !words.contains("CHERRY"), "{words}");
    chat.client.request("thread/resume", json!({ "threadId": first, "cwd": chat.folder, "model": "haiku" }), None).await.unwrap();
    let words = chat.ask(&first, &ids[4], ASK).await.to_uppercase();
    println!("after undo: {words}");
    assert!(words.contains("APPLE") && words.contains("BANANA") && words.contains("CHERRY"), "{words}");
    chat.client.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "runs the real Claude CLI"]
async fn helpers_go_on_and_report_when_the_chat_goes_back_during_a_turn() {
    let folder = tempfile::tempdir().unwrap();
    let mut chat = chat(&folder.path().canonicalize().unwrap());
    let (first, _) = chat.start(None).await;
    let ids: Vec<String> = (1..=5).map(uuid).collect();
    chat.ask(&first, &ids[0], "Code word: APPLE. Answer only OK.").await;
    let helpers = "Code word: BANANA. Start one background subagent with the Agent tool (run_in_background true). Its job: run the Bash command `sleep 45; echo SUB-$((40+2))` in the foreground and answer with its output. Also start the Bash command `sleep 40; echo SHELL-$((70+7))` with run_in_background true. Do not wait for them. Then answer STARTED.";
    chat.ask(&first, &ids[1], helpers).await;
    let input = json!([{ "type": "text", "text": "Run the Bash command `sleep 30; echo MAIN` in the foreground, then answer DONE." }]);
    chat.client.request("turn/start", json!({ "threadId": first, "clientTurnId": ids[2], "input": input }), None).await.unwrap();
    tokio::time::sleep(Duration::from_secs(8)).await;
    let state = chat.client.request("codebot/session/background", json!({ "threadId": first }), None).await.unwrap();
    assert_eq!(state, json!({ "tasks": 2, "sparesOnStop": true }));
    chat.client.request("turn/interrupt", json!({ "threadId": first, "turnId": ids[2], "keepsBackgroundWork": true }), None).await.unwrap();
    let ended = chat.next("turn/completed", &first).await;
    assert_eq!(ended["turn"]["status"], "interrupted");
    let state = chat.client.request("codebot/session/detach", json!({ "threadId": first }), None).await.unwrap();
    assert_eq!(state["tasks"], 2);
    let (second, forked) = chat.start(Some(json!({ "threadId": first, "beforeIds": [ids[1], ids[2]] }))).await;
    assert!(forked);
    let words = chat.ask(&second, &ids[3], ASK).await.to_uppercase();
    println!("with helpers running: {words}");
    assert!(words.contains("APPLE") && !words.contains("BANANA"), "{words}");
    let results = [chat.next(BACKGROUND_RESULT_METHOD, &first).await, chat.next(BACKGROUND_RESULT_METHOD, &first).await];
    println!("results: {results:?}");
    assert!(results.iter().any(|one| one["output"].as_str().is_some_and(|text| text.contains("SHELL-77"))), "{results:?}");
    assert!(results.iter().any(|one| one["text"].as_str().is_some_and(|text| text.contains("SUB-42"))), "{results:?}");
    let gone = async {
        while chat.client.thread_processes().iter().any(|(id, _)| *id == first) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(20), gone).await.expect("the old process ends after the last result");
    chat.client.stop().await;
}
