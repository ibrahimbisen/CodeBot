//! A ChatGPT turn that goes silent ends (`#checkStalls` of `app-server-client.ts`): after 15 minutes, or after 60 while
//! a tool runs. A question that waits for the user and the work of a subagent keep it.
use codebot_providers::codex::{CodexClient, CodexConfig, Event};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, ReadHalf, WriteHalf};
use tokio::sync::mpsc::UnboundedReceiver;

const MINUTE: Duration = Duration::from_secs(60);

struct World {
    client: CodexClient,
    events: UnboundedReceiver<Event>,
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    writer: WriteHalf<DuplexStream>,
}

impl World {
    fn new() -> Self {
        let (client, events) = CodexClient::new(CodexConfig::new("unused"));
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, writer) = tokio::io::split(server_io);
        client.attach(client_read, client_write);
        Self { client, events, lines: BufReader::new(server_read).lines(), writer }
    }

    async fn write(&mut self, message: Value) {
        self.writer.write_all(format!("{message}\n").as_bytes()).await.unwrap();
    }

    /// Codex tells something, and the app hears it.
    async fn tell(&mut self, method: &str, params: Value) {
        self.write(json!({ "method": method, "params": params })).await;
        assert_eq!(self.next().await.0, method);
    }

    async fn started(&mut self, thread: &str, turn: &str) {
        self.tell("turn/started", json!({ "threadId": thread, "turn": { "id": turn } })).await;
    }

    async fn item(&mut self, method: &str, item: Value) {
        self.tell(method, json!({ "threadId": "chat", "turnId": "turn", "item": item })).await;
    }

    async fn next(&mut self) -> (String, Value) {
        match tokio::time::timeout(MINUTE * 3, self.events.recv()).await.expect("nothing came").expect("closed") {
            Event::Notification { method, params } => (method, params),
            Event::Request { id, method, .. } => (method, json!({ "id": id })),
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn quiet(&mut self, time: Duration) {
        if let Ok(event) = tokio::time::timeout(time, self.events.recv()).await {
            panic!("the turn did not go on: {event:?}");
        }
    }

    /// What the client wrote last to Codex.
    async fn written(&mut self) -> Value {
        let line = tokio::time::timeout(MINUTE, self.lines.next_line()).await.expect("nothing was written");
        serde_json::from_str(&line.unwrap().unwrap()).unwrap()
    }

    async fn ends_as_stalled(&mut self) {
        let (method, params) = self.next().await;
        assert_eq!((method.as_str(), &params["causeCode"]), ("error", &json!("stalled")), "{params}");
        assert_eq!((&params["threadId"], &params["turnId"]), (&json!("chat"), &json!("turn")));
        assert!(params["message"].as_str().unwrap().starts_with("ChatGPT stopped responding"), "{params}");
        let (method, params) = self.next().await;
        assert_eq!((method.as_str(), &params["turn"]["status"]), ("turn/completed", &json!("failed")), "{params}");
        let stop = self.written().await;
        assert_eq!(stop["method"], "turn/interrupt");
        assert_eq!(stop["params"], json!({ "threadId": "chat", "turnId": "turn" }));
    }
}

#[tokio::test(start_paused = true)]
async fn a_silent_turn_ends_with_an_error() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    world.quiet(MINUTE * 14).await;
    world.ends_as_stalled().await;
    let late = json!({ "threadId": "chat", "turnId": "turn", "delta": "late" });
    world.write(json!({ "method": "item/agentMessage/delta", "params": late })).await;
    world.quiet(MINUTE * 30).await;
}

#[tokio::test(start_paused = true)]
async fn each_sign_of_the_turn_starts_the_time_again() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    for _ in 0..4 {
        world.quiet(MINUTE * 12).await;
        world.tell("item/agentMessage/delta", json!({ "threadId": "chat", "turnId": "turn", "delta": "more" })).await;
    }
    world.quiet(MINUTE * 14).await;
    world.ends_as_stalled().await;
}

#[tokio::test(start_paused = true)]
async fn a_tool_that_runs_gives_the_turn_an_hour() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    world.item("item/started", json!({ "id": "m", "type": "agentMessage" })).await;
    world.item("item/started", json!({ "id": "c", "type": "commandExecution" })).await;
    world.quiet(MINUTE * 59).await;
    world.ends_as_stalled().await;
}

#[tokio::test(start_paused = true)]
async fn a_tool_that_ended_no_longer_counts() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    world.item("item/started", json!({ "id": "c", "type": "commandExecution" })).await;
    world.item("item/completed", json!({ "id": "c", "type": "commandExecution" })).await;
    world.quiet(MINUTE * 14).await;
    world.ends_as_stalled().await;
}

#[tokio::test(start_paused = true)]
async fn a_question_to_the_user_keeps_the_turn() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    let params = json!({ "threadId": "chat", "turnId": "turn", "itemId": "c" });
    world.write(json!({ "id": 7, "method": "item/commandExecution/requestApproval", "params": params })).await;
    let (_, question) = world.next().await;
    world.quiet(MINUTE * 60 * 5).await;
    world.client.respond(question["id"].as_str().unwrap(), json!({ "decision": "accept" })).unwrap();
    assert_eq!(world.written().await, json!({ "id": 7, "result": { "decision": "accept" } }));
    world.quiet(MINUTE * 14).await;
    world.ends_as_stalled().await;
}

#[tokio::test(start_paused = true)]
async fn the_work_of_a_subagent_counts_for_its_chat() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    let spawn = json!({ "id": "s", "type": "collabAgentToolCall", "tool": "spawnAgent", "receiverThreadIds": ["helper"] });
    world.item("item/started", spawn.clone()).await;
    world.item("item/completed", spawn).await;
    world.started("helper", "part").await;
    for _ in 0..4 {
        world.quiet(MINUTE * 12).await;
        world.tell("item/agentMessage/delta", json!({ "threadId": "helper", "turnId": "part", "delta": "more" })).await;
    }
    world.quiet(MINUTE * 14).await;
    world.ends_as_stalled().await;
    assert_eq!(world.written().await["params"], json!({ "threadId": "helper", "turnId": "part" }));
}

#[tokio::test(start_paused = true)]
async fn a_finished_turn_is_left_alone() {
    let mut world = World::new();
    world.started("chat", "turn").await;
    world.tell("turn/completed", json!({ "threadId": "chat", "turn": { "id": "turn", "status": "completed" } })).await;
    world.quiet(MINUTE * 60 * 3).await;
}

#[tokio::test(start_paused = true)]
async fn a_turn_that_ended_before_its_start_was_confirmed_is_not_open() {
    let mut world = World::new();
    let client = world.client.clone();
    let start = tokio::spawn(async move { client.request("turn/start", json!({ "threadId": "other" })).await });
    let id = world.written().await["id"].clone();
    world.started("other", "early").await;
    world.tell("turn/completed", json!({ "threadId": "other", "turn": { "id": "early", "status": "completed" } })).await;
    world.write(json!({ "id": id, "result": { "turn": { "id": "early" } } })).await;
    start.await.unwrap().unwrap();

    world.started("chat", "turn").await;
    world.quiet(MINUTE * 14).await;
    world.ends_as_stalled().await;
    assert!(world.client.replace_for_next_turn(&[]).await, "the process holds only a turn that was given up");
}
