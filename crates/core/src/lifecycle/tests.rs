use super::host_retry::{self, AppHostLaunch, HostFuture, HostLaunch, HostStartRetry};
use super::local_servers::{LifeFuture, LocalServerLife, install_local_servers};
use super::*;
use codebot_app_services::{AppServices, ServiceError};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

type Log = Arc<Mutex<Vec<String>>>;

fn push(log: &Log, entry: impl Into<String>) {
    log.lock().unwrap().push(entry.into());
}

#[tokio::test]
async fn steps_start_in_order_and_a_failing_step_does_not_block_the_others() {
    let log: Log = Arc::default();
    let step = |name: &'static str, enabled: bool, result: Result<(), String>| {
        let log = Arc::clone(&log);
        Step::new(name, enabled, move || async move {
            push(&log, name);
            result
        })
    };
    let panicking = {
        let log = Arc::clone(&log);
        Step::new("panics", true, move || async move {
            push(&log, "panics");
            panic!("a broken service");
        })
    };
    let outcomes = run_steps(vec![
        step("first", true, Ok(())),
        step("fails", true, Err("no network".to_owned())),
        step("off", false, Ok(())),
        panicking,
        step("last", true, Ok(())),
    ])
    .await;
    assert_eq!(*log.lock().unwrap(), ["first", "fails", "panics", "last"]);
    assert_eq!(
        outcomes,
        [
            ("first", Outcome::Started),
            ("fails", Outcome::Failed("no network".to_owned())),
            ("off", Outcome::Skipped),
            ("panics", Outcome::Failed("panicked".to_owned())),
            ("last", Outcome::Started),
        ]
    );
}

/// A host whose phase the test sets, counting the starts.
struct FakeLaunch {
    phase: Mutex<Option<String>>,
    starts: AtomicUsize,
    start_takes: Duration,
    fails: bool,
    address: Mutex<Option<std::net::IpAddr>>,
}

impl FakeLaunch {
    fn new(phase: &str) -> Arc<Self> {
        Arc::new(Self {
            phase: Mutex::new(Some(phase.to_owned())),
            starts: AtomicUsize::new(0),
            start_takes: Duration::ZERO,
            fails: false,
            address: Mutex::default(),
        })
    }

    fn set_address(&self, address: Option<[u8; 4]>) {
        *self.address.lock().unwrap() = address.map(std::net::IpAddr::from);
    }

    fn set_phase(&self, phase: &str) {
        *self.phase.lock().unwrap() = Some(phase.to_owned());
    }
}

impl HostLaunch for FakeLaunch {
    fn phase(&self) -> HostFuture<'_, Option<String>> {
        Box::pin(async move { self.phase.lock().unwrap().clone() })
    }

    fn start_host(&self) -> HostFuture<'_, Result<(), String>> {
        Box::pin(async move {
            self.starts.fetch_add(1, Ordering::SeqCst);
            if !self.start_takes.is_zero() {
                tokio::time::sleep(self.start_takes).await;
            }
            if self.fails { Err("the account server is down".to_owned()) } else { Ok(()) }
        })
    }

    fn address(&self) -> Option<std::net::IpAddr> {
        *self.address.lock().unwrap()
    }
}

fn manual_clock() -> (Arc<AtomicU64>, host_retry::Clock) {
    let now = Arc::new(AtomicU64::new(0));
    let read = Arc::clone(&now);
    (now, Arc::new(move || read.load(Ordering::SeqCst)))
}

/// `host-start-retry.ts`: 10 s, 30 s, 1, 2, 5, then every 10 min after a start in a retry phase; online resets.
#[tokio::test]
async fn the_host_retry_waits_longer_after_each_start_and_resets_when_online() {
    let host = FakeLaunch::new("error");
    let (now, clock) = manual_clock();
    let retry = HostStartRetry::with_clock(host.clone(), clock, host_retry::CHECK_INTERVAL);
    let starts_at = |at: u64| {
        now.store(at, Ordering::SeqCst);
        let retry = Arc::clone(&retry);
        let host = Arc::clone(&host);
        async move {
            let before = host.starts.load(Ordering::SeqCst);
            retry.tick().await.unwrap();
            host.starts.load(Ordering::SeqCst) > before
        }
    };
    assert!(starts_at(0).await);
    assert!(!starts_at(5_000).await);
    assert!(starts_at(10_000).await);
    assert!(!starts_at(39_999).await);
    assert!(starts_at(40_000).await);
    assert!(starts_at(100_000).await);
    assert!(starts_at(220_000).await);
    assert!(starts_at(520_000).await);
    assert!(!starts_at(1_119_999).await);
    assert!(starts_at(1_120_000).await);
    assert!(starts_at(1_720_000).await, "the last delay stays 10 min");
    // Starting or online: no start; online resets the delays.
    host.set_phase("starting");
    assert!(!starts_at(5_000_000).await);
    host.set_phase("online");
    assert!(!starts_at(5_000_001).await);
    host.set_phase("idle");
    assert!(starts_at(5_000_002).await);
    assert!(!starts_at(5_010_001).await);
    assert!(starts_at(5_010_002).await, "after a reset the first delay is 10 s again");
    host.set_phase("unconfigured");
    assert!(!starts_at(5_030_001).await);
    assert!(starts_at(5_040_002).await);
}

#[tokio::test]
async fn a_host_that_could_not_start_is_tried_again_when_the_network_is_back() {
    let host = FakeLaunch::new("error");
    let (now, clock) = manual_clock();
    let retry = HostStartRetry::with_clock(host.clone(), clock, host_retry::CHECK_INTERVAL);
    let starts_at = async |at: u64| {
        now.store(at, Ordering::SeqCst);
        retry.tick().await.unwrap();
        host.starts.load(Ordering::SeqCst)
    };
    let mut starts = 0;
    for at in [0, 10_000, 40_000, 100_000, 220_000, 520_000] {
        starts += 1;
        assert_eq!(starts_at(at).await, starts);
    }
    assert_eq!(starts_at(530_000).await, 6, "the next try without a network is 10 minutes later");
    host.set_address(Some([192, 168, 1, 5]));
    assert_eq!(starts_at(535_000).await, 7, "the network is back");
    assert_eq!(starts_at(540_000).await, 7);
    assert_eq!(starts_at(545_000).await, 8, "the delays start again at 10 s");
    host.set_address(None);
    assert_eq!(starts_at(550_000).await, 8);
    host.set_address(Some([192, 168, 1, 5]));
    assert_eq!(starts_at(555_000).await, 9, "the same address after a time without a network");
}

#[tokio::test]
async fn a_failed_host_start_is_an_error_of_the_tick_and_counts_as_a_start() {
    let host = Arc::new(FakeLaunch {
        phase: Mutex::new(Some("error".to_owned())),
        starts: AtomicUsize::new(0),
        start_takes: Duration::ZERO,
        fails: true,
        address: Mutex::default(),
    });
    let (now, clock) = manual_clock();
    let retry = HostStartRetry::with_clock(host.clone(), clock, host_retry::CHECK_INTERVAL);
    assert_eq!(retry.tick().await, Err("the account server is down".to_owned()));
    now.store(9_999, Ordering::SeqCst);
    assert_eq!(retry.tick().await, Ok(()));
    assert_eq!(host.starts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_tick_while_one_runs_waits_for_it_and_starts_nothing() {
    let host = Arc::new(FakeLaunch {
        phase: Mutex::new(Some("error".to_owned())),
        starts: AtomicUsize::new(0),
        start_takes: Duration::from_millis(100),
        fails: false,
        address: Mutex::default(),
    });
    let (_now, clock) = manual_clock();
    let retry = HostStartRetry::with_clock(host.clone(), clock, host_retry::CHECK_INTERVAL);
    let (first, second) = tokio::join!(retry.tick(), async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        retry.tick().await
    });
    assert_eq!((first, second), (Ok(()), Ok(())));
    assert_eq!(host.starts.load(Ordering::SeqCst), 1);
}

/// The timer ticks every interval, the first time after one interval; `stop` ends it and waits for a running start.
#[tokio::test(start_paused = true)]
async fn the_host_retry_timer_ticks_until_stopped_and_stop_waits_for_a_running_start() {
    let host = Arc::new(FakeLaunch {
        phase: Mutex::new(Some("starting".to_owned())),
        starts: AtomicUsize::new(0),
        start_takes: Duration::from_secs(3),
        fails: false,
        address: Mutex::default(),
    });
    let (now, clock) = manual_clock();
    let retry = HostStartRetry::with_clock(host.clone(), clock, host_retry::CHECK_INTERVAL);
    retry.start();
    retry.start();
    assert!(retry.is_running());
    tokio::time::sleep(Duration::from_secs(4)).await;
    host.set_phase("error");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(host.starts.load(Ordering::SeqCst), 1, "the first tick, at 5 s");
    // The start runs until 8 s; stop waits for it.
    let stopped_at = tokio::time::Instant::now();
    retry.stop().await;
    assert!(tokio::time::Instant::now() - stopped_at >= Duration::from_secs(2));
    assert!(!retry.is_running());
    now.store(1_000_000, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(host.starts.load(Ordering::SeqCst), 1, "no tick after the stop");
}

#[test]
fn only_a_configured_host_enabled_on_launch_starts_by_itself() {
    assert!(host_retry::should_auto_start_host(&json!({ "configured": true, "enabledOnLaunch": true })));
    assert!(!host_retry::should_auto_start_host(&json!({ "configured": true, "enabledOnLaunch": false })));
    assert!(!host_retry::should_auto_start_host(&json!({ "configured": false, "enabledOnLaunch": true })));
    assert!(!host_retry::should_auto_start_host(&json!({})));
}

struct FakeHost {
    status: Value,
    starts: Arc<Mutex<Vec<bool>>>,
}

#[async_trait::async_trait]
impl codebot_app_services::HostService for FakeHost {
    async fn get_status(&self) -> Result<Value, ServiceError> {
        Ok(self.status.clone())
    }

    async fn start(&self, automatic: bool) -> Result<Value, ServiceError> {
        self.starts.lock().unwrap().push(automatic);
        Ok(self.status.clone())
    }
}

struct FakeAccount(Value);

#[async_trait::async_trait]
impl codebot_app_services::CentralAuth for FakeAccount {
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(self.0.clone())
    }
}

/// `startHost` of `launchPublishRetry`: `shouldAutoStartHost`, a signed-in account, then `host.start(true)`.
#[tokio::test]
async fn the_app_host_starts_only_when_enabled_on_launch_and_signed_in() {
    let cases = [
        (json!({ "phase": "error", "configured": true, "enabledOnLaunch": true }), "signed_in", vec![true]),
        (json!({ "phase": "error", "configured": true, "enabledOnLaunch": true }), "signed_out", vec![]),
        (json!({ "phase": "error", "configured": true, "enabledOnLaunch": true }), "error", vec![]),
        (json!({ "phase": "idle", "configured": true, "enabledOnLaunch": false }), "signed_in", vec![]),
        (json!({ "phase": "unconfigured", "configured": false, "enabledOnLaunch": false }), "signed_in", vec![]),
    ];
    for (status, account, expected) in cases {
        let services = AppServices::not_ready();
        let starts: Arc<Mutex<Vec<bool>>> = Arc::default();
        services.install_host(Arc::new(FakeHost { status: status.clone(), starts: Arc::clone(&starts) }));
        services.install_account(Arc::new(FakeAccount(json!({ "status": account }))));
        let launch = AppHostLaunch::new(services);
        assert_eq!(launch.phase().await.as_deref(), status["phase"].as_str());
        launch.start_host().await.unwrap();
        assert_eq!(*starts.lock().unwrap(), expected, "{status} {account}");
    }
    // No host installed: no phase, so the tick does nothing.
    assert_eq!(AppHostLaunch::new(AppServices::not_ready()).phase().await, None);
}

/// Records the life calls of the servers on this computer.
struct FakeServers(Log);

impl LocalServerLife for FakeServers {
    fn load(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            push(&self.0, "servers: load");
            Ok(())
        })
    }
    fn initialize(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            push(&self.0, "servers: initialize");
            Ok(())
        })
    }
    fn account_changed(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            push(&self.0, "servers: accountChanged");
            Ok(())
        })
    }
    fn stop(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            push(&self.0, "servers: stop");
            Ok(())
        })
    }
}

/// The whole core of an app (a temporary data folder): the start list runs once in Electron's order, and the quit
/// (`Background::shutdown`) runs the stops in `TEARDOWN_ORDER`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_starts_its_services_once_and_the_quit_runs_their_stops_in_order() {
    crate::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
    // The app starts its services while it registers: the fake must be in place before, not installed after.
    let log: Log = Arc::default();
    super::local_servers::preset::set(Arc::new(FakeServers(Arc::clone(&log))));
    let services = crate::Services::register_with(config);
    let context = services.context.clone().expect("an app core has a context");
    for (order, name) in [(14.0, "before 14.5"), (15.0, "after 14.5"), (21.5, "after 21"), (56.0, "before 57"), (58.0, "after 57")]
    {
        let log = Arc::clone(&log);
        context.on_shutdown(order, name, move || async move { push(&log, name) });
    }

    start(&context);
    let teardown_steps = services.background.teardown.len();
    start(&context);
    assert_eq!(services.background.teardown.len(), teardown_steps, "a second start adds nothing");

    let lifecycle = lifecycle(&context);
    let outcomes = tokio::time::timeout(Duration::from_secs(10), lifecycle.started()).await.expect("the start ends");
    assert_eq!(
        outcomes,
        [
            ("the machine alert check", Outcome::Skipped),
            ("the servers on this computer", Outcome::Started),
            ("the routine scheduler", Outcome::Started),
            ("the launch publish retry", Outcome::Started),
        ]
    );
    assert_eq!(*log.lock().unwrap(), ["servers: load", "servers: initialize", "servers: accountChanged"]);
    let retry = lifecycle.host_retry.clone().expect("the app has the launch publish retry");
    assert!(retry.is_running());

    log.lock().unwrap().clear();
    tokio::time::timeout(Duration::from_secs(60), services.background.clone().shutdown()).await.expect("the quit ends");
    assert!(!retry.is_running(), "the quit stopped the launch publish retry");
    let log = log.lock().unwrap().clone();
    let at = |name: &str| log.iter().position(|entry| entry == name).unwrap_or_else(|| panic!("{name} in {log:?}"));
    assert!(at("before 14.5") < at("after 14.5"));
    assert!(at("before 57") < at("servers: stop") && at("servers: stop") < at("after 57"));
}

/// A local server child has no launch publish retry and no servers of its own (Electron: `localServerChild ? null`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_server_child_starts_no_retry_and_no_local_servers() {
    crate::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let child = codebot_app_services::LocalServerChild {
        agent_root: data.path().join("agents"),
        server_name: "Test".to_owned(),
        runtime_root: Some(data.path().join("runtimes")),
    };
    let config = crate::ServicesConfig::with_shared_folders(vec![])
        .with_user_data(data.path().to_path_buf())
        .with_local_server_child(Some(child));
    let services = crate::Services::register_with(config);
    let context = services.context.clone().expect("an app core has a context");
    let log: Log = Arc::default();
    install_local_servers(&context, Arc::new(FakeServers(Arc::clone(&log))));
    start(&context);
    let lifecycle = lifecycle(&context);
    let outcomes = tokio::time::timeout(Duration::from_secs(10), lifecycle.started()).await.expect("the start ends");
    assert_eq!(outcomes[1], ("the servers on this computer", Outcome::Skipped));
    assert_eq!(outcomes[3], ("the launch publish retry", Outcome::Skipped));
    assert!(lifecycle.host_retry.is_none());
    tokio::time::timeout(Duration::from_secs(60), services.background.clone().shutdown()).await.expect("the quit ends");
    assert!(log.lock().unwrap().is_empty(), "nothing of the servers on this computer ran");
}

/// Its agents live in the folder of the server and run the provider programs of the app that started it. The tables that
/// they made in the folder of the first server come along, one time.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_server_child_has_its_own_folder_and_the_programs_of_the_app() {
    use codebot_db::agent_tables::{AgentTables, SchemaChange};
    crate::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    let own = data.path().join("Servers").join("s1");
    let first = AgentTables::new(&crate::agent_groups::codebot_root(data.path(), false).join("Shared"));
    for (agent, table) in [("mine", "plants"), ("of-another-server", "salaries")] {
        let create = format!("CREATE TABLE {table} (name TEXT)");
        first.execute(agent, &create, vec![], Some(SchemaChange::Create)).unwrap().unwrap();
    }
    let db = codebot_db::endpoints::MainDb::new(Some(data.path().to_path_buf()));
    db.call("db:init", &json!({ "userData": data.path().display().to_string(), "appVersion": "0.0.0" })).unwrap();
    let agent = "INSERT INTO projection_agents (agent_id, model, sort_order, agent_json, last_event_sequence)
        VALUES ('mine', 'm', 0, '{\"id\":\"mine\",\"threadId\":null,\"workspacePath\":\"/w1\"}', 0)";
    db.with_db(|db| db.connection().execute(agent, [])).unwrap().unwrap();
    drop(db);
    let (used, unused) = (data.path().join("runtimes").join("claude"), data.path().join("provider-runtimes"));
    for folder in [&used, &unused.join("claude")] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let child = codebot_app_services::LocalServerChild {
        agent_root: own.clone(),
        server_name: "Test".to_owned(),
        runtime_root: Some(data.path().join("runtimes")),
    };
    let config = crate::ServicesConfig::with_shared_folders(vec![])
        .with_user_data(data.path().to_path_buf())
        .with_local_server_child(Some(child));
    let services = crate::Services::register_with(config);
    let context = services.context.clone().expect("an app core has a context");
    crate::channels::agent::host(&context);
    let shared = own.join("Shared");
    assert_eq!(context.services.agents().shared_root().await.unwrap(), shared);
    let names = |tables: &AgentTables| tables.list_shared().unwrap().into_iter().map(|table| table.name).collect::<Vec<_>>();
    assert_eq!(names(&AgentTables::new(&shared)), ["plants"]);
    assert_eq!(names(&first), ["plants", "salaries"]);
    assert_eq!(crate::channels::provider_admin::runtime_root(&context), data.path().join("runtimes"));
    for _ in 0..100 {
        if !unused.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!((used.exists(), unused.exists()), (true, false), "only the copies of an older version go away");
    tokio::time::timeout(Duration::from_secs(60), services.background.clone().shutdown()).await.expect("the quit ends");
}

/// The whole app (a temporary data folder, its real lifecycle): a routine that is due when the app starts is found by
/// the started scheduler and handed to the agent host. The agent of the routine does not exist, so the host refuses and
/// the run ends `failed` ("Unknown agent"): not `queued` with no delivery, which is what an app without a started
/// scheduler or without an answer to its enqueue events leaves. The agent side with a real mailbox and a fake provider
/// is in `crates/agent-host/tests/routine_run.rs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_started_app_fires_a_due_routine_and_the_agent_host_answers() {
    use codebot_db::routines::RoutineStore;
    crate::channels::use_test_keys(None);
    let data = tempfile::tempdir().unwrap();
    // The data folder has a database with one daily routine whose 09:00 passed an hour ago (a closed or sleeping app).
    {
        let db = codebot_db::endpoints::MainDb::new(Some(data.path().to_path_buf()));
        assert!(db.call("db:init", &json!({ "userData": data.path().display().to_string(), "appVersion": "0.0.0" })).is_ok());
        let schedule = json!({ "kind": "daily", "time": "09:00" });
        let now = codebot_workflows::schedule::to_iso(codebot_workflows::timer::system_clock());
        db.with_db(|db| {
            let store = RoutineStore::new(db, "agent").unwrap();
            store
                .create(&json!({
                    "ownerId": "a1", "routineId": "r1", "triggerId": "t1", "now": now, "name": "Daily", "instruction": "Check",
                    "active": true, "timezone": "America/Chicago", "schedule": schedule, "limitPolicy": "wait",
                    "missedPolicy": "run-once", "runIn": "chat",
                    "payload": { "name": "Daily", "instruction": "Check", "active": true, "timezone": "America/Chicago", "schedule": schedule, "ownerId": "a1" }
                }))
                .unwrap();
            let past = codebot_workflows::schedule::to_iso(codebot_workflows::timer::system_clock() - 3_600_000);
            store.advance_trigger("r1", "t1", &past, &now).unwrap();
        })
        .unwrap();
    }
    let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
    let services = crate::Services::register_with(config);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let (status, error) = loop {
        let context = services.context.clone().expect("an app core has a context");
        let found = context
            .db
            .with_db(|db| RoutineStore::new(db, "agent").unwrap().list_runs("a1", "r1", 10, true).unwrap())
            .unwrap_or_default();
        if let Some(run) = found.iter().find(|run| run["status"] == "failed") {
            break (run["status"].clone(), run["error"].clone());
        }
        assert!(tokio::time::Instant::now() < deadline, "no run ended: {found:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(status, "failed");
    let error = error.as_str().unwrap_or_default().to_owned();
    assert!(error.to_lowercase().contains("agent"), "the host refused the unknown agent: {error}");
    assert!(services.background.routines.is_running(), "the scheduler runs");
    tokio::time::timeout(Duration::from_secs(60), services.background.clone().shutdown()).await.expect("the quit ends");
}
