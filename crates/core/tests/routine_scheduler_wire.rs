//! The routine scheduler in core, end to end on the Rust side: a real database file, a real `RoutineTimer`, and the
//! host protocol (`workflows:scheduler.*`) over the sidecar's line protocol. No model, no mailbox: the test plays the host.
use codebot_bridge::server::{EventSink, ExitReason, Registry, ServerConfig, serve};
use codebot_core::domain_endpoints::renderer_may_call;
use codebot_core::routine_scheduler::{self, HostHooks, RoutineScheduler};
use codebot_db::endpoints::MainDb;
use codebot_db::routines::RoutineStore;
use codebot_workflows::scheduler::{Run, SchedulerHooks};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

type Lines = tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>;

struct Wire {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: Lines,
    backlog: Vec<Value>,
    next_id: u64,
    server: tokio::task::JoinHandle<ExitReason>,
}

impl Wire {
    async fn start(registry: Registry) -> Self {
        let (client, server_side) = tokio::io::duplex(1 << 16);
        let (sr, sw) = tokio::io::split(server_side);
        let server = tokio::spawn(serve(
            BufReader::new(sr),
            sw,
            registry,
            ServerConfig::default(),
            CancellationToken::new(),
        ));
        let (cr, write) = tokio::io::split(client);
        let mut wire = Self {
            write,
            lines: BufReader::new(cr).lines(),
            backlog: Vec::new(),
            next_id: 0,
            server,
        };
        assert_eq!(
            wire.take(|v| v["event"] == "$/ready").await["event"],
            "$/ready"
        );
        wire
    }

    /// The next message that `want` accepts; others wait in the backlog for a later call.
    async fn take(&mut self, want: impl Fn(&Value) -> bool) -> Value {
        if let Some(at) = self.backlog.iter().position(&want) {
            return self.backlog.remove(at);
        }
        loop {
            let line = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
                .await
                .expect("timeout")
                .unwrap()
                .expect("closed");
            let message: Value = serde_json::from_str(&line).unwrap();
            if want(&message) {
                return message;
            }
            self.backlog.push(message);
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.write
            .write_all(
                format!(
                    "{}\n",
                    json!({ "id": id, "method": method, "params": params })
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        self.take(|v| v["id"] == id).await
    }

    async fn event(&mut self, name: &str) -> Value {
        self.take(|v| v["event"] == name).await["payload"].clone()
    }

    async fn finish(mut self) {
        assert_eq!(
            self.call("shutdown", Value::Null).await["result"]["ok"],
            true
        );
        assert_eq!(self.server.await.unwrap(), ExitReason::Requested);
    }
}

fn open_database(dir: &std::path::Path) -> Arc<MainDb> {
    let db = Arc::new(MainDb::new(Some(dir.to_path_buf())));
    let opened = db.call("db:init", &json!({}));
    assert!(opened.is_ok(), "{:?}", opened.err().map(|e| e.message));
    db
}

/// A `once` routine whose time passed long ago, so it is due at once.
fn create_due_routine(db: &MainDb) {
    let created = db
        .with_db(|db| {
            let schedule = json!({ "kind": "once", "date": "2020-01-01", "time": "10:00" });
            RoutineStore::new(db, "agent").unwrap().create(&json!({
                "ownerId": "a1", "routineId": "r1", "triggerId": "t1", "now": "2020-01-01T00:00:00.000Z",
                "name": "Launch", "instruction": "Go", "active": true, "timezone": "UTC", "schedule": schedule,
                "limitPolicy": "wait", "missedPolicy": "run-once", "runIn": "chat",
                "payload": { "name": "Launch", "instruction": "Go", "active": true, "timezone": "UTC", "schedule": schedule, "ownerId": "a1" }
            }))
        })
        .expect("the database is open");
    assert!(
        created.is_ok(),
        "{:?}",
        created.err().map(|e| e.to_string())
    );
}

#[test]
fn the_scheduler_names_are_registered_and_hidden_from_the_renderer() {
    let mut registry = Registry::new();
    routine_scheduler::register(
        &mut registry,
        RoutineScheduler::new(Arc::new(MainDb::new(None))),
    );
    let methods = registry.methods();
    for name in routine_scheduler::METHODS {
        assert!(methods.iter().any(|m| m == name), "{name}");
        assert!(
            !renderer_may_call(name),
            "{name} must stay hidden from the renderer"
        );
    }
}

#[tokio::test]
async fn a_due_routine_is_queued_and_handed_to_the_host() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_database(dir.path());
    create_due_routine(&db);
    let scheduler = RoutineScheduler::new(Arc::clone(&db));
    let mut registry = Registry::with_builtin();
    routine_scheduler::register(&mut registry, Arc::clone(&scheduler));
    let mut wire = Wire::start(registry).await;

    assert_eq!(
        wire.call("workflows:scheduler.arm", Value::Null).await["result"]["running"],
        false
    );
    assert_eq!(
        wire.call("workflows:scheduler.state", json!({ "excludedAgents": [] }))
            .await["result"]["running"],
        false
    );
    assert_eq!(
        wire.call("workflows:scheduler.start", Value::Null).await["result"]["started"],
        true
    );
    assert_eq!(
        wire.call("workflows:scheduler.start", Value::Null).await["result"]["started"],
        false,
        "a second start does nothing"
    );

    // The timer found the routine, created the run in the database and asks the host to queue it.
    let enqueue = wire.event("workflows:scheduler.enqueue").await;
    let run = &enqueue["run"];
    assert_eq!(
        (
            run["agentId"].clone(),
            run["routineId"].clone(),
            run["status"].clone()
        ),
        (json!("a1"), json!("r1"), json!("queued"))
    );
    assert_eq!(run["deliveryId"], Value::Null);
    let run_id = run["id"].as_str().unwrap().to_owned();
    assert_eq!(
        wire.call("workflows:scheduler.enqueued", json!({ "runId": run_id }))
            .await["result"]["matched"],
        true
    );
    assert_eq!(
        wire.call("workflows:scheduler.enqueued", json!({ "runId": run_id }))
            .await["result"]["matched"],
        false,
        "one answer per request"
    );
    assert_eq!(
        wire.event("workflows:scheduler.changed").await["agentId"],
        "a1"
    );

    let (routine, runs) = db
        .with_db(|db| {
            let store = RoutineStore::new(db, "agent").unwrap();
            (
                store.get("a1", "r1").unwrap().unwrap(),
                store.list_runs("a1", "r1", 10, true).unwrap(),
            )
        })
        .unwrap();
    assert_eq!(
        routine["active"], false,
        "a once routine completes after its run is queued"
    );
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (runs[0]["id"].clone(), runs[0]["kind"].clone()),
        (json!(run_id), json!("scheduled"))
    );

    assert_eq!(
        wire.call("workflows:scheduler.stop", Value::Null).await["result"]["running"],
        false
    );
    assert!(!scheduler.is_running());
    wire.finish().await;
}

#[tokio::test]
async fn start_needs_an_open_database() {
    let scheduler = RoutineScheduler::new(Arc::new(MainDb::new(None)));
    let mut registry = Registry::with_builtin();
    routine_scheduler::register(&mut registry, Arc::clone(&scheduler));
    let mut wire = Wire::start(registry).await;
    let reply = wire.call("workflows:scheduler.start", Value::Null).await;
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains("db:init"),
        "{reply}"
    );
    assert!(!scheduler.is_running());
    wire.finish().await;
}

/// An `EventSink` only exists inside a call, so the test grabs one the way the scheduler does.
async fn grab_sink() -> (EventSink, Wire) {
    let slot: Arc<Mutex<Option<EventSink>>> = Arc::default();
    let mut registry = Registry::with_builtin();
    let keep = Arc::clone(&slot);
    registry.register("test.grab", move |call| {
        *keep.lock().unwrap() = Some(call.events.clone());
        async { Ok(json!(true)) }
    });
    let mut wire = Wire::start(registry).await;
    wire.call("test.grab", Value::Null).await;
    let sink = slot.lock().unwrap().take().expect("the call left its sink");
    (sink, wire)
}

fn run(id: &str) -> Run {
    Run {
        id: id.into(),
        owner_id: "a1".into(),
        routine_id: "r1".into(),
        handle_id: None,
        scheduled_for: "2026-01-01T00:00:00.000Z".into(),
        status: "queued".into(),
    }
}

#[tokio::test]
async fn an_enqueue_waits_for_the_host_answer_and_reports_a_refusal() {
    let (sink, mut wire) = grab_sink().await;
    let hooks = Arc::new(HostHooks::with_answer_time(sink, Duration::from_secs(5)));

    let accepted = tokio::spawn({
        let hooks = Arc::clone(&hooks);
        async move { hooks.enqueue_run(&run("u1")).await }
    });
    let event = wire.event("workflows:scheduler.enqueue").await;
    assert_eq!(event["run"]["id"], "u1");
    assert!(hooks.answer_enqueue("u1", None));
    assert_eq!(accepted.await.unwrap(), Ok(()));

    let refused = tokio::spawn({
        let hooks = Arc::clone(&hooks);
        async move { hooks.enqueue_run(&run("u2")).await }
    });
    wire.event("workflows:scheduler.enqueue").await;
    assert!(hooks.answer_enqueue("u2", Some("The agent is gone.".into())));
    assert_eq!(refused.await.unwrap(), Err("The agent is gone.".to_owned()));
    wire.finish().await;
}

#[tokio::test]
async fn an_enqueue_without_an_answer_fails_and_a_late_answer_finds_nothing() {
    let (sink, mut wire) = grab_sink().await;
    let hooks = HostHooks::with_answer_time(sink, Duration::from_millis(100));
    assert_eq!(
        hooks.enqueue_run(&run("u3")).await,
        Err("The host did not answer the enqueue request.".to_owned())
    );
    wire.event("workflows:scheduler.enqueue").await;
    assert!(!hooks.answer_enqueue("u3", None));
    wire.finish().await;
}

#[tokio::test]
async fn changes_and_errors_become_events() {
    let (sink, mut wire) = grab_sink().await;
    let hooks = HostHooks::new(sink);
    hooks.state_changed("a1");
    hooks.emit_error("routine_delivery_failed", "boom", Some("a1"));
    assert_eq!(
        wire.event("workflows:scheduler.changed").await["agentId"],
        "a1"
    );
    let error = wire.event("workflows:scheduler.error").await;
    assert_eq!(
        (
            error["code"].clone(),
            error["error"].clone(),
            error["agentId"].clone()
        ),
        (json!("routine_delivery_failed"), json!("boom"), json!("a1"))
    );
    wire.finish().await;
}

/// A `once` routine of a channel whose time passed long ago, so it is due at once.
fn create_due_channel_routine(db: &MainDb) {
    let schedule = json!({ "kind": "once", "date": "2020-01-01", "time": "10:00" });
    let created = db
        .with_db(|db| {
            // The routine belongs to a channel row (foreign key of `projection_channel_routines`).
            db.connection()
                .execute(
                    "INSERT INTO projection_channels (channel_id, channel_json) VALUES ('c1', ?)",
                    [json!({ "id": "c1", "name": "Digest", "members": [], "archived": false }).to_string()],
                )
                .expect("a channel row");
            RoutineStore::new(db, "channel").unwrap().create(&json!({
                "ownerId": "c1", "routineId": "cr1", "triggerId": "ct1", "now": "2020-01-01T00:00:00.000Z",
                "name": "Digest", "instruction": "Post the digest", "active": true, "timezone": "UTC", "schedule": schedule,
                "limitPolicy": "wait", "missedPolicy": "run-once", "runIn": "chat",
                "payload": { "ownerId": "c1" }
            }))
        })
        .expect("the database is open");
    assert!(created.is_ok(), "{:?}", created.err().map(|e| e.to_string()));
}

#[tokio::test]
async fn a_due_channel_routine_is_handed_to_the_host_as_a_channel_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_database(dir.path());
    create_due_channel_routine(&db);
    let scheduler = RoutineScheduler::new(Arc::clone(&db));
    let mut registry = Registry::with_builtin();
    routine_scheduler::register(&mut registry, Arc::clone(&scheduler));
    let mut wire = Wire::start(registry).await;
    assert_eq!(wire.call("workflows:scheduler.start", Value::Null).await["result"]["started"], true);

    let enqueue = wire.event("workflows:scheduler.enqueue").await;
    assert_eq!(enqueue["ownerKind"], "channel");
    let run = &enqueue["run"];
    assert_eq!((run["agentId"].clone(), run["routineId"].clone()), (json!("c1"), json!("cr1")));
    let run_id = run["id"].as_str().unwrap().to_owned();
    assert_eq!(
        wire.call("workflows:scheduler.enqueued", json!({ "runId": run_id })).await["result"]["matched"],
        true
    );
    let changed = wire.event("workflows:scheduler.changed").await;
    assert_eq!((changed["channelId"].clone(), changed["ownerKind"].clone()), (json!("c1"), json!("channel")));

    let runs = db.with_db(|db| RoutineStore::new(db, "channel").unwrap().list_runs("c1", "cr1", 10, true).unwrap()).unwrap();
    assert_eq!((runs.len(), runs[0]["id"].clone(), runs[0]["kind"].clone()), (1, json!(run_id), json!("scheduled")));
    wire.call("workflows:scheduler.stop", Value::Null).await;
    wire.finish().await;
}

#[tokio::test]
async fn an_excluded_agent_id_does_not_exclude_a_channel() {
    let dir = tempfile::tempdir().unwrap();
    let db = open_database(dir.path());
    create_due_channel_routine(&db);
    let scheduler = RoutineScheduler::new(Arc::clone(&db));
    let mut registry = Registry::with_builtin();
    routine_scheduler::register(&mut registry, Arc::clone(&scheduler));
    let mut wire = Wire::start(registry).await;
    // The state is pushed before the first pass; the agent keys and the channel keys do not mix.
    wire.call("workflows:scheduler.start", Value::Null).await;
    wire.call("workflows:scheduler.state", json!({ "excludedAgents": ["c1"] })).await;
    let enqueue = wire.event("workflows:scheduler.enqueue").await;
    assert_eq!(enqueue["run"]["agentId"], "c1", "an excluded agent id is not an excluded channel id");
    wire.call("workflows:scheduler.stop", Value::Null).await;
    wire.finish().await;
}

#[tokio::test]
async fn channel_hooks_read_their_own_state_keys() {
    let (sink, mut wire) = grab_sink().await;
    let hooks = HostHooks::for_channels(sink);
    hooks.set_state(&json!({ "excludedAgents": ["x"], "excludedChannels": ["c9"], "usageLimitedChannels": ["c2"],
        "liveChannelRuns": [{ "channelId": "c3", "routineId": "r3" }], "liveRuns": [{ "agentId": "a", "routineId": "r" }] }));
    assert_eq!(hooks.excluded_agents(), ["c9".to_owned()].into_iter().collect());
    assert!(hooks.usage_limited("c2") && !hooks.usage_limited("x"));
    assert!(hooks.has_live_run("c3", "r3") && !hooks.has_live_run("a", "r"));
    wire.finish().await;
}
