//! The engines give their state back while an operation waits for the app (`yield*` in the TypeScript code): a lane of the
//! drain scheduler or a thread that waits holds back no other agent, and it goes on with what the others changed.
use codebot_runtime::host_ports::engines::{DRAIN_CHANGED_EVENT, Engines};
use codebot_runtime::host_ports::{HostCall, HostLink, NativeHost};
use codebot_runtime::service::RuntimeService;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq)]
enum Gate {
    Shut,
    Waiting,
    Open,
    Panics,
}

/// The app: one idle chat for each agent. A call with a gate waits until the test opens it.
#[derive(Default)]
struct App {
    gates: Mutex<HashMap<String, Gate>>,
    moved: Condvar,
    seen: Mutex<Vec<String>>,
    events: Mutex<Vec<Value>>,
}

fn key(call: &HostCall) -> String {
    format!("{} {}", call.name, call.args.first().and_then(Value::as_str).unwrap_or(""))
}

impl App {
    fn shut(&self, call: &str) {
        self.gates.lock().unwrap().insert(call.to_string(), Gate::Shut);
    }

    fn open(&self, call: &str, gate: Gate) {
        self.gates.lock().unwrap().insert(call.to_string(), gate);
        self.moved.notify_all();
    }

    async fn waits_at(&self, call: &str) {
        until(call, || self.gates.lock().unwrap().get(call) == Some(&Gate::Waiting)).await;
    }

    fn count(&self, call: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|seen| *seen == call).count()
    }

    fn answer(call: &HostCall) -> Value {
        match call.name.as_str() {
            "providers.isReady" | "personAccounts.mayStart" => json!(true),
            name if name.ends_with(".mayDrain") => json!(true),
            "store.list" | "compaction.heldThreads" | "conversation.activeSnapshots" => json!([]),
            _ => Value::Null,
        }
    }
}

impl NativeHost for App {
    fn call(&self, call: &HostCall) -> Result<Value, String> {
        self.call_waiting(call, &mut || {})
    }

    fn call_waiting(&self, call: &HostCall, on_wait: &mut dyn FnMut()) -> Result<Value, String> {
        let name = key(call);
        self.seen.lock().unwrap().push(name.clone());
        if self.gates.lock().unwrap().get(&name) == Some(&Gate::Shut) {
            on_wait();
            let mut gates = self.gates.lock().unwrap();
            gates.insert(name.clone(), Gate::Waiting);
            let (gates, end) = self.moved.wait_timeout_while(gates, LIMIT, |gates| gates.get(&name) == Some(&Gate::Waiting)).unwrap();
            assert!(!end.timed_out(), "nobody opened {name}");
            let panics = gates.get(&name) == Some(&Gate::Panics);
            drop(gates);
            assert!(!panics, "the app panicked in {name}");
        }
        Ok(Self::answer(call))
    }

    fn notify(&self, event: &'static str, payload: &Value) -> bool {
        if event == DRAIN_CHANGED_EVENT {
            self.events.lock().unwrap().push(payload.clone());
        }
        true
    }
}

async fn until(what: &str, met: impl Fn() -> bool) {
    let waits = async {
        while !met() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(LIMIT, waits).await.unwrap_or_else(|_| panic!("not in time: {what}"));
}

fn engines() -> (Arc<App>, Arc<Engines>) {
    let (app, link) = (Arc::new(App::default()), Arc::new(HostLink::default()));
    link.attach_native(Arc::clone(&app) as Arc<dyn NativeHost>);
    (app, Arc::new(Engines::new(Arc::new(RuntimeService::new()), link)))
}

/// The result of a request, which must not wait for the operation that waits.
async fn ask(engines: &Engines, method: &str, params: Value) -> Value {
    let reply = tokio::time::timeout(LIMIT / 4, engines.call(method, params)).await;
    let reply = reply.unwrap_or_else(|_| panic!("{method} waited for another operation")).unwrap();
    assert_eq!(reply["status"], json!("ok"), "{method}: {reply}");
    reply["result"].clone()
}

fn start(engines: &Arc<Engines>, method: &'static str, params: Value) -> tokio::task::JoinHandle<Result<Value, String>> {
    let engines = Arc::clone(engines);
    tokio::spawn(async move { engines.call(method, params).await.map(|reply| reply["result"].clone()).map_err(|error| error.message) })
}

const NEW_CHAT: [&str; 2] = ["hooks.startRequestedNewChat a1", "hooks.startRequestedNewChat a2"];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lane_that_waits_for_the_app_holds_back_no_other_agent() {
    let (app, engines) = engines();
    ask(&engines, "runtime:drain.init", json!({ "ownLanes": true })).await;
    app.shut(NEW_CHAT[0]);
    ask(&engines, "runtime:drain.scheduleDrain", json!({ "agentId": "a1" })).await;
    app.waits_at(NEW_CHAT[0]).await;
    assert!(engines.drain_tasks(Some("a2")).is_none());

    ask(&engines, "runtime:drain.scheduleDrain", json!({ "agentId": "a2" })).await;
    until("the lane of the other agent", || app.count(NEW_CHAT[1]) == 1 && engines.drain_tasks(Some("a2")).is_none()).await;
    ask(&engines, "runtime:drain.scheduleDrain", json!({ "agentId": "a1" })).await;
    assert_eq!(ask(&engines, "runtime:drain.stats", json!({})).await["lanes"], json!(1), "the lane of a1 runs once");
    let ends = engines.drain_tasks(Some("a1")).expect("the lane of a1 runs");
    let all = engines.drain_tasks(None).expect("a lane runs");
    let waits = tokio::spawn(async move {
        ends.await;
        all.await;
    });
    assert!(!waits.is_finished());

    app.open(NEW_CHAT[0], Gate::Open);
    tokio::time::timeout(LIMIT, waits).await.expect("the lane ends").unwrap();
    assert!(engines.drain_tasks(None).is_none());
    assert_eq!(app.count(NEW_CHAT[0]), 1);
    assert_eq!(*app.events.lock().unwrap(), Vec::<Value>::new(), "a lane with nothing to tell sends no event");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operation_goes_on_with_what_the_others_changed_while_it_waited() {
    let (app, engines) = engines();
    app.shut("hooks.isDeleting a1");
    let hold = start(&engines, "runtime:drain.ownChatHold", json!({ "agentId": "a1" }));
    app.waits_at("hooks.isDeleting a1").await;
    ask(&engines, "runtime:drain.holdSessionSettings", json!({ "agentId": "a1" })).await;
    app.open("hooks.isDeleting a1", Gate::Open);
    assert_eq!(hold.await.unwrap(), Ok(json!("session-settings")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panic_during_a_wait_leaves_the_state_with_the_others() {
    let (app, engines) = engines();
    ask(&engines, "runtime:drain.init", json!({ "ownLanes": true })).await;
    ask(&engines, "runtime:drain.holdSessionSettings", json!({ "agentId": "a2" })).await;
    app.shut(NEW_CHAT[0]);
    ask(&engines, "runtime:drain.scheduleDrain", json!({ "agentId": "a1" })).await;
    app.waits_at(NEW_CHAT[0]).await;
    app.open(NEW_CHAT[0], Gate::Panics);
    let told = || app.events.lock().unwrap().first().cloned();
    until("the event of the lane", || told().is_some()).await;
    assert_eq!(told(), Some(json!({ "cause": "lane", "agentId": "a1", "error": "The engine panicked." })));
    until("the end of the lane", || engines.drain_tasks(None).is_none()).await;
    assert_eq!(ask(&engines, "runtime:drain.holdsSessionSettings", json!({ "agentId": "a2" })).await, json!(true));
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_thread_that_waits_for_the_app_holds_back_only_its_own_section() {
    let (app, engines) = engines();
    for thread in ["t1", "t2"] {
        ask(&engines, "runtime:threads.setPendingHandoff", json!({ "threadId": thread, "handoff": format!("history of {thread}") })).await;
    }
    let delete = |thread: &str| {
        start(&engines, "runtime:threads.deletePendingHandoff", json!({ "threadId": thread, "sent": format!("history of {thread}") }))
    };
    let consume = async |thread: &str| ask(&engines, "runtime:threads.consumePendingHandoff", json!({ "threadId": thread })).await;
    let removes = || app.seen.lock().unwrap().iter().filter(|call| call.starts_with("fs.rm ")).cloned().collect::<Vec<_>>();
    app.shut(&removed("t1"));
    let first = delete("t1");
    app.waits_at(&removed("t1")).await;
    let second = delete("t2");
    assert_eq!(consume("t1").await, json!("history of t1"));
    assert_eq!(consume("t2").await, json!("history of t2"));
    assert_eq!(removes(), [removed("t1")], "the handoff files change one after the other");
    app.open(&removed("t1"), Gate::Open);
    for deleted in [first, second] {
        assert_eq!(tokio::time::timeout(LIMIT, deleted).await.unwrap().unwrap(), Ok(Value::Null));
    }
    assert_eq!(removes(), [removed("t1"), removed("t2")]);
    assert_eq!((consume("t1").await, consume("t2").await), (Value::Null, Value::Null));
}

/// The call that removes the handoff file of `thread`.
fn removed(thread: &str) -> String {
    use sha2::{Digest, Sha256};
    let name: String = Sha256::digest(thread.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect();
    format!("fs.rm provider-handoffs/{name}")
}
