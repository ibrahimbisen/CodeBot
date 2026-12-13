//! Computer Use supervision against a fake driver: a shell process stands in for the process, and the test itself listens on the
//! driver socket. Nothing here starts the real cua-driver.
#![cfg(unix)]

use codebot_remote::cua::Endpoint;
use codebot_remote::mcp::{PermissionRead, PermissionReader};
use codebot_remote::permissions::{ComputerUsePermission, ComputerUseStatus, MacPermissionId};
use codebot_remote::process::{SpawnSpec, Spawner};
use codebot_remote::supervisor::{Event, Options, Supervisor};
use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::UnixListener;
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

struct FakeDriver {
    script: String,
    bind: bool,
    fail: bool,
    /// One answer line for every request line the driver gets (none: requests are swallowed).
    reply: Option<String>,
    specs: Mutex<Vec<SpawnSpec>>,
    listeners: Mutex<Vec<JoinHandle<()>>>,
}

impl FakeDriver {
    fn new(script: &str) -> Arc<Self> {
        Arc::new(Self { script: script.into(), bind: true, fail: false, reply: None, specs: Mutex::default(), listeners: Mutex::default() })
    }
    fn stop_listening(&self) {
        for l in self.listeners.lock().unwrap().drain(..) {
            l.abort();
        }
    }
}

impl Spawner for FakeDriver {
    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Child> {
        self.specs.lock().unwrap().push(spec.clone());
        if self.fail {
            return Err(std::io::Error::other("no such driver"));
        }
        if self.bind {
            let listener = UnixListener::bind(&spec.args[2])?;
            let reply = self.reply.clone();
            self.listeners.lock().unwrap().push(tokio::spawn(async move {
                while let Ok((mut c, _)) = listener.accept().await {
                    let reply = reply.clone();
                    tokio::spawn(async move {
                        let mut buffer = [0u8; 4096];
                        while let Ok(n) = c.read(&mut buffer).await {
                            if n == 0 {
                                break;
                            }
                            if let Some(reply) = &reply {
                                for _ in buffer[..n].iter().filter(|b| **b == b'\n') {
                                    let _ = tokio::io::AsyncWriteExt::write_all(&mut c, format!("{reply}\n").as_bytes()).await;
                                }
                            }
                        }
                    });
                }
            }));
        }
        Command::new("sh").arg("-c").arg(&self.script).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()
    }
}

struct Script {
    answers: Mutex<VecDeque<Result<PermissionRead, String>>>,
    last: Mutex<Result<PermissionRead, String>>,
    calls: AtomicUsize,
}

impl Script {
    fn always(r: Result<PermissionRead, String>) -> Arc<Self> {
        Arc::new(Self { answers: Mutex::default(), last: Mutex::new(r), calls: AtomicUsize::new(0) })
    }
}

impl PermissionReader for Script {
    fn read<'a>(&'a self, _c: &'a Path, _a: &'a [String], _p: &'a str, _w: bool) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<PermissionRead, String>> + Send + 'a>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self.answers.lock().unwrap().pop_front().unwrap_or_else(|| self.last.lock().unwrap().clone());
        Box::pin(async move { next })
    }
}

fn granted(screen: bool, accessibility: bool) -> Result<PermissionRead, String> {
    Ok(PermissionRead {
        permissions: vec![ComputerUsePermission { id: MacPermissionId::ScreenRecording, granted: screen }, ComputerUsePermission { id: MacPermissionId::Accessibility, granted: accessibility }],
        wayland_input_refused: false,
    })
}

struct Rig {
    sup: Supervisor,
    rx: mpsc::Receiver<Event>,
    dir: tempfile::TempDir,
    fake: Arc<FakeDriver>,
}

fn opts(dir: &Path) -> Options {
    let mut o = Options::new(Some(dir.join("driver-bin")), Endpoint::UnixSocket { directory: dir.join("d").to_string_lossy().into_owned() }, "darwin", true, "com.example.host");
    o.ready_timeout = Duration::from_millis(800);
    o.poll = Duration::from_millis(20);
    o.orphan_stop_timeout = Duration::from_millis(400);
    o.recheck_delays = vec![Duration::from_millis(60), Duration::from_millis(60)];
    o.stop_grace = Duration::from_secs(2);
    o
}

fn rig(fake: Arc<FakeDriver>, reader: Arc<Script>, tweak: impl FnOnce(&mut Options)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut o = opts(dir.path());
    tweak(&mut o);
    let (tx, rx) = mpsc::channel(256);
    let sup = Supervisor::new(o, fake.clone(), reader, tx, Arc::new(AtomicBool::new(false)));
    Rig { sup, rx, dir, fake }
}

fn drain(rx: &mut mpsc::Receiver<Event>) -> Vec<Event> {
    let mut out = vec![];
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

async fn until(rx: &mut mpsc::Receiver<Event>, seen: &mut Vec<Event>, pred: impl Fn(&Event) -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !seen.iter().any(&pred) {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(e)) => seen.push(e),
            _ => panic!("event not seen: {seen:?}"),
        }
    }
}

fn is_status(e: &Event, status: ComputerUseStatus) -> bool {
    matches!(e, Event::State(s) if s.status == status)
}

#[tokio::test]
async fn starts_driver_reads_permissions_and_announces_mcp_server() {
    let mut r = rig(FakeDriver::new("cat >/dev/null"), Script::always(granted(true, true)), |_| {});
    let state = r.sup.state().await;
    assert_eq!(state.status, ComputerUseStatus::Ready);
    assert!(r.sup.running());
    let spec = r.fake.specs.lock().unwrap()[0].clone();
    let socket = r.dir.path().join("d/driver.sock").to_string_lossy().into_owned();
    assert_eq!(spec.args, vec!["serve", "--socket", &socket, "--no-overlay"]);
    assert_eq!(spec.env["CUA_DRIVER_EMBEDDED"], "1");
    assert_eq!(spec.env["CUA_DRIVER_PARENT_LIVENESS_STDIN"], "1");
    assert_eq!(spec.env["CUA_DRIVER_HOST_BUNDLE_ID"], "com.example.host");
    assert_eq!(spec.env["CUA_DRIVER_CLICK_GAP_MS"], "60");
    assert_eq!(spec.env["CUA_DRIVER_RS_TELEMETRY_ENABLED"], "0");
    assert!(spec.pipe_stdin);
    let events = drain(&mut r.rx);
    let mcp = events.iter().find_map(|e| if let Event::McpServer(Some(c)) = e { Some(c.clone()) } else { None }).expect("mcp announced");
    assert_eq!(mcp.id, "codebot-computer-use");
    let tap = r.dir.path().join("d/tap.sock").to_string_lossy().into_owned();
    assert_eq!(mcp.args, vec!["mcp", "--socket", &tap], "providers connect to the tap");
    assert_eq!(mcp.command, r.dir.path().join("driver-bin").to_string_lossy());
    assert_eq!(r.sup.mcp_server_for_providers().unwrap(), mcp);
    // a second check changes nothing and publishes nothing new
    assert_eq!(r.sup.state().await.status, ComputerUseStatus::Ready);
    assert!(drain(&mut r.rx).iter().all(|e| !matches!(e, Event::State(_) | Event::McpServer(_))));
    // the socket directory is private
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(r.dir.path().join("d")).unwrap().permissions().mode() & 0o777, 0o700);
    // closing the driver's stdin ends it quickly (the grace period is 2 s, the driver exits on its own)
    let started = std::time::Instant::now();
    r.sup.stop().await;
    assert!(started.elapsed() < Duration::from_millis(1_400), "{:?}", started.elapsed());
    assert!(!r.sup.running());
    assert!(!r.dir.path().join("d/driver.sock").exists());
}

#[tokio::test]
async fn missing_permissions_stop_the_driver() {
    let r = rig(FakeDriver::new("cat >/dev/null"), Script::always(granted(true, false)), |_| {});
    let state = r.sup.state().await;
    assert_eq!(state.status, ComputerUseStatus::PermissionsRequired);
    assert_eq!(r.sup.missing_permissions(), vec![MacPermissionId::Accessibility]);
    assert!(!r.sup.running());
    assert!(r.sup.mcp_server_for_providers().is_none());
}

#[tokio::test]
async fn accessibility_refusal_makes_restart_required() {
    let r = rig(FakeDriver::new("cat >/dev/null"), Script::always(granted(true, true)), |_| {});
    assert_eq!(r.sup.state().await.status, ComputerUseStatus::Ready);
    r.sup.require_restart().await;
    assert_eq!(r.sup.last_state().status, ComputerUseStatus::RestartRequired);
    assert!(r.sup.mcp_server_for_providers().is_none(), "providers lose the server until restart");
    assert_eq!(r.sup.state().await.status, ComputerUseStatus::RestartRequired);
    r.sup.shutdown().await;
}

#[tokio::test]
async fn the_tap_in_front_of_the_driver_reports_refusals_and_actions() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let mut fake = FakeDriver::new("cat >/dev/null");
    Arc::get_mut(&mut fake).unwrap().reply = Some(r#"{"ok":false,"error":"AXError -25211 refused"}"#.into());
    let mut r = rig(fake, Script::always(granted(true, true)), |_| {});
    assert_eq!(r.sup.state().await.status, ComputerUseStatus::Ready);
    let tap = r.dir.path().join("d/tap.sock");
    assert_eq!(r.sup.tap_address(), tap.to_string_lossy());
    let env = r.fake.specs.lock().unwrap()[0].env.clone();
    assert_eq!(env["CUA_DRIVER_KEEP_DISPLAY_AWAKE"], "0", "the daemon is told the tap listens");
    let stream = tokio::net::UnixStream::connect(&tap).await.unwrap();
    let (read, mut write) = stream.into_split();
    write.write_all(b"{\"method\":\"call\",\"name\":\"click\",\"args\":{\"pid\":3,\"window_id\":8,\"x\":1,\"y\":1}}\n").await.unwrap();
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await.unwrap();
    assert!(line.contains("tool_invocation_failed"), "{line}");
    let mut seen = vec![];
    until(&mut r.rx, &mut seen, |e| is_status(e, ComputerUseStatus::RestartRequired)).await;
    assert!(seen.iter().any(|e| matches!(e, Event::ToolCall)));
    assert!(seen.iter().any(|e| matches!(e, Event::Action(Some(a)) if a.pid == Some(3.0) && a.window_id == Some(8.0))));
    assert_eq!(r.sup.last_action(10_000.0).map(|a| a.tool), Some("click".to_string()));
    r.sup.shutdown().await;
    assert!(!tap.exists(), "stopping the driver closes the tap");
    assert!(r.sup.last_action(10_000.0).is_none());
}

#[tokio::test]
async fn failures_become_error_states_with_reasons() {
    // reader fails
    let r = rig(FakeDriver::new("cat >/dev/null"), Script::always(Err("boom".into())), |_| {});
    let s = r.sup.state().await;
    assert_eq!((s.status, s.message.as_deref()), (ComputerUseStatus::Error, Some("status.computerUse.driverNoAnswer")));
    assert_eq!(s.message_args.unwrap()["reason"], "boom");
    assert_eq!(serde_json::to_value(r.sup.last_state()).unwrap()["messageArgs"]["reason"], "boom");
    r.sup.shutdown().await;
    // driver cannot be spawned
    let mut fake = FakeDriver::new("");
    Arc::get_mut(&mut fake).unwrap().fail = true;
    let r = rig(fake, Script::always(granted(true, true)), |_| {});
    let s = r.sup.state().await;
    assert_eq!(s.message.as_deref(), Some("status.computerUse.driverNotStarted"));
    assert!(s.message_args.unwrap()["reason"].as_str().unwrap().contains("no such driver"));
    // socket never appears
    let mut fake = FakeDriver::new("cat >/dev/null");
    Arc::get_mut(&mut fake).unwrap().bind = false;
    let r = rig(fake, Script::always(granted(true, true)), |o| o.ready_timeout = Duration::from_millis(150));
    let s = r.sup.state().await;
    assert_eq!(s.message.as_deref(), Some("status.computerUse.driverNotStarted"));
    assert!(s.message_args.unwrap()["reason"].as_str().unwrap().contains("did not accept a connection"));
    assert!(!r.sup.running(), "a driver that never answered is stopped");
}

#[tokio::test]
async fn unsupported_and_missing_driver_states() {
    let r = rig(FakeDriver::new(""), Script::always(granted(true, true)), |o| o.supported = false);
    assert_eq!(r.sup.state().await.status, ComputerUseStatus::Unsupported);
    let r = rig(FakeDriver::new(""), Script::always(granted(true, true)), |o| o.executable = None);
    let s = r.sup.state().await;
    assert_eq!((s.status, s.message.as_deref()), (ComputerUseStatus::DriverMissing, Some("status.computerUse.driverMissing")));
    assert!(r.fake.specs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn long_socket_path_and_shared_directory_are_refused() {
    let r = rig(FakeDriver::new(""), Script::always(granted(true, true)), |o| {
        o.endpoint = Endpoint::UnixSocket { directory: format!("/tmp/{}", "x".repeat(120)) };
    });
    let s = r.sup.state().await;
    assert!(s.message_args.unwrap()["reason"].as_str().unwrap().contains("characters, and this system allows 103"));
    // existing directory open to others
    let r = rig(FakeDriver::new("cat >/dev/null"), Script::always(granted(true, true)), |_| {});
    let d = r.dir.path().join("d");
    std::fs::create_dir(&d).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755)).unwrap();
    let s = r.sup.state().await;
    assert!(s.message_args.unwrap()["reason"].as_str().unwrap().contains("is open to other users"));
    assert!(r.fake.specs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn orphaned_driver_is_asked_to_shut_down_first() {
    let r = rig(FakeDriver::new("cat >/dev/null"), Script::always(granted(true, true)), |_| {});
    let d = r.dir.path().join("d");
    std::fs::create_dir(&d).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let listener = UnixListener::bind(d.join("driver.sock")).unwrap();
    let got = Arc::new(Mutex::new(String::new()));
    let sink = got.clone();
    // The old driver closes its socket when it receives the shutdown request.
    let orphan = tokio::spawn(async move {
        if let Ok((mut c, _)) = listener.accept().await {
            let mut buf = Vec::new();
            let _ = c.read_to_end(&mut buf).await;
            *sink.lock().unwrap() = String::from_utf8_lossy(&buf).into_owned();
        }
        // listener dropped here
    });
    let mut r = r;
    let state = r.sup.state().await;
    orphan.await.unwrap();
    assert_eq!(*got.lock().unwrap(), "{\"method\":\"shutdown\"}\n");
    assert_eq!(state.status, ComputerUseStatus::Ready);
    let events = drain(&mut r.rx);
    assert!(events.iter().any(|e| matches!(e, Event::Diagnostic(m) if m.contains("stopping a Computer Use driver that a previous run left running"))));
    r.sup.shutdown().await;
}

#[tokio::test]
async fn keep_alive_restarts_the_check_after_the_driver_dies_and_backs_off() {
    // The driver lives 300 ms and exits with code 3.
    let mut r = rig(FakeDriver::new("sleep 0.3; exit 3"), Script::always(granted(true, true)), |_| {});
    assert_eq!(r.sup.state().await.status, ComputerUseStatus::Ready);
    let mut seen = drain(&mut r.rx);
    until(&mut r.rx, &mut seen, |e| is_status(e, ComputerUseStatus::Error)).await;
    assert!(seen.iter().any(|e| matches!(e, Event::Diagnostic(m) if m == "CodeBot: the Computer Use driver stopped with code 3.\n")));
    assert!(seen.iter().any(|e| matches!(e, Event::McpServer(None))), "providers are told the server is gone");
    let error = seen.iter().find_map(|e| if let Event::State(s) = e { Some(s.clone()).filter(|s| s.status == ComputerUseStatus::Error) } else { None });
    assert_eq!(error.unwrap().message.as_deref(), Some("status.computerUse.driverStopped"));
    // old listener goes away with the old driver; the recheck starts a new driver and the state is Ready again
    r.fake.stop_listening();
    seen.clear();
    until(&mut r.rx, &mut seen, |e| is_status(e, ComputerUseStatus::Ready)).await;
    assert!(r.fake.specs.lock().unwrap().len() >= 2);
    r.sup.shutdown().await;
    assert!(!r.sup.running());
}

#[tokio::test]
async fn recheck_gives_up_after_the_delay_list_and_quit_stops_it() {
    let mut fake = FakeDriver::new("");
    Arc::get_mut(&mut fake).unwrap().fail = true;
    let r = rig(fake, Script::always(granted(true, true)), |o| o.recheck_delays = vec![Duration::from_millis(40), Duration::from_millis(40)]);
    r.sup.warm_up().await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    // 1 from warm_up + 2 rechecks, then it gives up
    assert_eq!(r.fake.specs.lock().unwrap().len(), 3);
    // after shutdown nothing runs again
    let r2 = rig(Arc::new(FakeDriver { script: String::new(), bind: true, fail: true, reply: None, specs: Mutex::default(), listeners: Mutex::default() }), Script::always(granted(true, true)), |o| o.recheck_delays = vec![Duration::from_millis(100)]);
    r2.sup.warm_up().await;
    r2.sup.shutdown().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(r2.fake.specs.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn warm_up_is_quiet_and_stops_a_driver_that_is_not_ready() {
    let mut r = rig(FakeDriver::new("cat >/dev/null"), Script::always(granted(true, true)), |_| {});
    r.sup.warm_up().await;
    // Ready: the driver stays up, but warm-up announced nothing to providers
    assert!(r.sup.running());
    assert!(drain(&mut r.rx).iter().all(|e| !matches!(e, Event::McpServer(_))));
    r.sup.shutdown().await;
}

// ---- conformance against golden-cua.json (recorded from the TS CuaDriverRuntime by golden/record-cua.mjs) ----

fn golden() -> serde_json::Value {
    serde_json::from_str(include_str!("golden/golden-cua.json")).unwrap()
}

/// TS state messages are rendered English; the Rust side sends the key (and arguments) that TS renders.
fn rendered(key: &str) -> &'static str {
    match key {
        "status.computerUse.unsupported" => "Computer Use is available on macOS, Windows and Linux.",
        "status.computerUse.driverMissing" => "This build of CodeBot carries no Computer Use driver.",
        other => panic!("no text for {other}"),
    }
}

#[tokio::test]
async fn states_and_mcp_config_match_the_recorded_ts_runtime() {
    for case in golden()["scenarios"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let reader = match name {
            "ready" => Script::always(granted(true, true)),
            "screen-only" => Script::always(granted(true, false)),
            "none" => Script::always(granted(false, false)),
            "read-fails" => Script::always(Err("boom".into())),
            _ => Script::always(granted(true, true)),
        };
        let r = rig(FakeDriver::new("cat >/dev/null"), reader, |o| {
            o.executable = (name != "driver-missing").then(|| "/fake/cua-driver".into());
            o.supported = name != "unsupported";
        });
        let state = serde_json::to_value(r.sup.state().await).unwrap();
        let want = &case["state"];
        assert_eq!(state["status"], want["status"], "{name}");
        assert_eq!(state["permissions"], want["permissions"], "{name}");
        match name {
            "unsupported" | "driver-missing" => assert_eq!(rendered(state["message"].as_str().unwrap()), want["message"].as_str().unwrap(), "{name}"),
            "read-fails" => {
                assert_eq!(state["message"], "status.computerUse.driverNoAnswer");
                assert_eq!(want["message"], format!("The Computer Use driver did not answer. {}", state["messageArgs"]["reason"].as_str().unwrap()));
            }
            _ => assert_eq!(state["message"], want["message"], "{name}"),
        }
        let missing: Vec<String> = r.sup.missing_permissions().iter().map(|m| serde_json::to_value(m).unwrap().as_str().unwrap().to_string()).collect();
        assert_eq!(serde_json::to_value(&missing).unwrap(), case["missing"], "{name}");
        assert_eq!(r.sup.running(), case["running"].as_bool().unwrap(), "{name}");
        let mine = r.sup.mcp_server_for_providers().map(|c| serde_json::to_value(c).unwrap());
        match (&mine, &case["mcpServerForProviders"]) {
            (None, serde_json::Value::Null) => {}
            (Some(mine), want) => {
                // Both point providers at the tap socket.
                let (mut mine, mut want) = (mine.clone(), want.clone());
                assert_eq!(want["args"][2], "<DIR>/tap.sock");
                assert!(mine["args"][2].as_str().unwrap().ends_with("/d/tap.sock"));
                mine["args"][2] = "-".into();
                want["args"][2] = "-".into();
                assert_eq!(mine, want, "{name}");
            }
            other => panic!("{name}: {other:?}"),
        }
        r.sup.shutdown().await;
    }
}

#[test]
fn permission_result_parsing_matches_ts() {
    use codebot_remote::mcp::{read_permission_result, wayland_backend_failed};
    let g = golden();
    for case in g["permissionResults"].as_array().unwrap() {
        for platform in ["darwin", "linux"] {
            let got = serde_json::to_value(read_permission_result(&case["input"], platform)).unwrap();
            assert_eq!(got, case[platform], "{} {platform}", case["input"]);
        }
    }
    for case in g["waylandCases"].as_array().unwrap() {
        assert_eq!(wayland_backend_failed(&case["input"]), case["failed"].as_bool().unwrap(), "{}", case["input"]);
    }
}

#[tokio::test]
async fn mcp_reader_talks_json_rpc_over_stdio_to_a_fake_proxy() {
    use codebot_remote::mcp::McpPermissionReader;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-mcp");
    // answers initialize (id 1) and check_permissions (id 2), ignoring the notification line in between
    std::fs::write(
        &script,
        "#!/bin/sh\nread a\necho '{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{}}'\necho '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-06-18\",\"capabilities\":{},\"serverInfo\":{\"name\":\"x\",\"version\":\"1\"}}}'\nread b\nread c\necho '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"structuredContent\":{\"screen_recording\":true,\"accessibility\":false}}}'\nsleep 5\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let read = McpPermissionReader.read(&script, &["mcp".into(), "--socket".into(), "/x".into()], "darwin", false).await.unwrap();
    assert_eq!(read.permissions, vec![ComputerUsePermission { id: MacPermissionId::ScreenRecording, granted: true }, ComputerUsePermission { id: MacPermissionId::Accessibility, granted: false }]);
    // a proxy that dies at once is an error, not a hang
    let dead = dir.path().join("dead");
    std::fs::write(&dead, "#!/bin/sh\nexit 1\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dead, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    assert!(McpPermissionReader.read(&dead, &[], "darwin", false).await.is_err());
}
