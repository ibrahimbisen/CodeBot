use super::super::{CodexRuntimeClient, RuntimeClient, RuntimeEvent, lock};
use super::CodexTurnContext;
use codebot_providers::codex::CodexConfig;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc::UnboundedReceiver;

type Log = Arc<Mutex<Vec<(String, Value)>>>;

/// Codex as the app sees it. A message can ask it to "refuse" the turn, to let it "fail", to "compact" the chat, or to
/// "quit" in the turn; else the turn ends at once.
struct Codex {
    client: CodexRuntimeClient,
    log: Log,
    events: UnboundedReceiver<RuntimeEvent>,
}

async fn serve(server: DuplexStream, log: Log) {
    let (read, mut write) = tokio::io::split(server);
    let mut lines = BufReader::new(read).lines();
    let mut turns = 0;
    while let Ok(Some(line)) = lines.next_line().await {
        let message: Value = serde_json::from_str(&line).unwrap();
        let (method, params) = (message["method"].as_str().unwrap().to_string(), message["params"].clone());
        lock(&log).push((method.clone(), params.clone()));
        let said = params["input"].as_array().and_then(|input| input.last()).map(|item| item["text"].clone());
        let said = said.as_ref().and_then(Value::as_str).unwrap_or_default();
        if said == "refuse" {
            let error = json!({ "id": message["id"], "error": { "code": -32000, "message": "no" } });
            write.write_all(format!("{error}\n").as_bytes()).await.unwrap();
            continue;
        }
        turns += 1;
        let turn = json!({ "id": format!("turn-{turns}"), "status": if said == "fail" { "failed" } else { "completed" } });
        let mut out = vec![json!({ "id": message["id"], "result": { "thread": { "id": "chat" }, "turn": turn } })];
        if method == "turn/start" {
            out.push(json!({ "method": "turn/started", "params": { "threadId": "chat", "turn": turn } }));
            if said == "compact" {
                out.push(json!({ "method": "thread/compacted", "params": { "threadId": "chat" } }));
            }
            if said != "quit" {
                out.push(json!({ "method": "turn/completed", "params": { "threadId": "chat", "turn": turn } }));
            }
        }
        for message in out {
            write.write_all(format!("{message}\n").as_bytes()).await.unwrap();
        }
        if said == "quit" {
            return;
        }
    }
}

fn agent(memories: &[&str]) -> Value {
    let memories: Vec<Value> = memories
        .iter()
        .map(|text| json!({ "id": text.split(' ').next_back(), "text": text, "origin": "manual" }))
        .collect();
    json!({
        "threadId": "chat",
        "developerInstructions": "Be kind.",
        "memoryContext": { "memories": memories, "storedCount": memories.len(), "limit": 256 },
        "sectionTeammates": { "name": "Team", "members": [{ "id": "a2", "name": "Ada", "title": "Writer" }] },
        "savedLogins": true,
        "fileMapNote": "The file map is in MAP.md.",
    })
}

const EVERYTHING: [&str; 4] =
    ["<codebot_saved_memories>", "<codebot_section_teammates>", "<codebot_saved_logins>", "The file map"];

impl Codex {
    fn new(context: &CodexTurnContext) -> Self {
        let client = CodexRuntimeClient::new(CodexConfig::new("unused"), context.clone());
        let (app, server) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(app);
        client.client.attach(read, write);
        let log = Log::default();
        tokio::spawn(serve(server, log.clone()));
        let events = client.take_events().unwrap();
        Self { client, log, events }
    }

    async fn open(&self, method: &str, params: Value) -> Value {
        self.client.request(method, params, None).await.unwrap();
        lock(&self.log).last().unwrap().1.clone()
    }

    /// Sends a message and waits for the end of its turn. The answer is what Codex got in front of it.
    async fn say(&mut self, text: &str) -> Vec<String> {
        let params = json!({ "threadId": "chat", "input": [{ "type": "text", "text": text }] });
        if self.client.request("turn/start", params, None).await.is_ok() {
            loop {
                let event = tokio::time::timeout(Duration::from_secs(5), self.events.recv()).await.unwrap().unwrap();
                match event {
                    RuntimeEvent::Notification { method, .. } if method == "turn/completed" => break,
                    RuntimeEvent::Exit { .. } => break,
                    _ => {}
                }
            }
        }
        let log = lock(&self.log);
        let input = log.last().unwrap().1["input"].as_array().unwrap();
        let mut texts: Vec<String> = input.iter().map(|item| item["text"].as_str().unwrap().to_string()).collect();
        assert_eq!(texts.pop().as_deref(), Some(text));
        texts
    }
}

fn assert_starts(blocks: &[String], starts: &[&str]) {
    assert_eq!(blocks.len(), starts.len(), "{blocks:#?}");
    for (block, start) in blocks.iter().zip(starts) {
        assert!(block.starts_with(start), "{block} does not start with {start}");
    }
}

#[tokio::test]
async fn a_chat_gets_what_it_must_know_in_front_of_its_first_message() {
    let mut codex = Codex::new(&CodexTurnContext::default());
    let wire = codex.open("thread/start", agent(&["The user likes tea"])).await;
    assert_eq!(wire["developerInstructions"], "Be kind.");
    assert_eq!((wire.get("memoryContext"), wire.get("savedLogins")), (None, None));
    let blocks = codex.say("hello").await;
    assert_starts(&blocks, &EVERYTHING);
    assert!(blocks[0].contains("The user likes tea") && blocks[1].contains("Ada"));
    assert_starts(&codex.say("again").await, &[]);

    codex.open("thread/resume", agent(&["The user likes tea", "The user moved to Kraków"])).await;
    let blocks = codex.say("and now").await;
    assert!(blocks[0].contains("The user moved to Kraków"), "{blocks:?}");
    assert_eq!(blocks.len(), 1);
}

#[tokio::test]
async fn a_lost_turn_and_a_compaction_send_it_again() {
    let mut codex = Codex::new(&CodexTurnContext::default());
    codex.open("thread/start", agent(&["The user likes tea"])).await;
    for lost in ["refuse", "fail", "compact"] {
        codex.say(lost).await;
        assert_starts(&codex.say("hello").await, &EVERYTHING);
        assert_starts(&codex.say("again").await, &[]);
    }
}

#[tokio::test]
async fn a_new_process_goes_on_with_what_the_chat_knows() {
    let context = CodexTurnContext::default();
    let mut codex = Codex::new(&context);
    codex.open("thread/start", agent(&["The user likes tea"])).await;
    codex.say("hello").await;
    codex.client.stop().await;

    let mut codex = Codex::new(&context);
    codex.open("thread/resume", agent(&["The user likes tea"])).await;
    assert_starts(&codex.say("hello").await, &[]);
    codex.say("quit").await;

    let mut codex = Codex::new(&context);
    codex.open("thread/resume", agent(&["The user likes tea"])).await;
    assert_starts(&codex.say("hello").await, &EVERYTHING);
    codex.client.release_thread("chat", false).await.unwrap();
    codex.open("thread/resume", agent(&["The user likes tea"])).await;
    assert_starts(&codex.say("hello").await, &EVERYTHING);
}
