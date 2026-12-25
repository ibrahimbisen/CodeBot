//! Behaviour tests with fakes: no real Sunshine, Moonlight or cua-driver, no screen access.

use codebot_remote::daemon::{DaemonClient, DaemonError};
use codebot_remote::lock::{self, LockProblem, RuntimePaths};
use codebot_remote::permissions::{self, ComputerUsePermission, ComputerUseStatus, MacPermissionId};
use codebot_remote::process::{ProcEvent, SpawnSpec, Spawner};
use codebot_remote::sunshine::{self, LaunchOptions, Launcher, PhraseWatcher, SunshineConf};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

#[test]
fn phrase_watcher_finds_split_phrase() {
    let mut w = PhraseWatcher::new("No screen capture permission");
    assert!(!w.feed("blah No screen "));
    assert!(w.feed("capture permission yes"));
    assert!(!PhraseWatcher::new("abc").feed("ab"));
}

#[test]
fn port_math_matches_ts() {
    assert_eq!(sunshine::port_family(47_989), (47_984, 48_010));
    assert!(sunshine::families_overlap(47_989, 48_000));
    assert!(!sunshine::families_overlap(47_989, 47_989 + sunshine::BASE_PORT_STEP));
    assert_eq!(sunshine::https_port(47_989), 47_990);
}

#[cfg_attr(windows, ignore = "the recording has POSIX paths")]
#[test]
fn sunshine_conf_text_matches_ts_template() {
    let text = sunshine::sunshine_conf(&SunshineConf { state_dir: "/s", platform: "darwin", base_port: 47_989, selected_display_id: Some("3"), software_encoder: false });
    let want = "sunshine_name = CodeBot Remote Desktop\nport = 47989\nupnp = disabled\nstream_audio = enabled\norigin_web_ui_allowed = pc\naddress_family = ipv4\nbind_address = 127.0.0.1\ncredentials_file = /s/sunshine-credentials.json\nfile_state = /s/sunshine-state.json\nfile_apps = /s/sunshine-apps.json\npkey = /s/sunshine-key.pem\ncert = /s/sunshine-cert.pem\nlog_path = /s/sunshine.log\noutput_name = 3\nsystem_tray = disabled\n";
    assert_eq!(text, want);
    let linux = sunshine::sunshine_conf(&SunshineConf { state_dir: "/s", platform: "linux", base_port: 1, selected_display_id: None, software_encoder: false });
    assert!(linux.ends_with("capture = x11\nencoder = software\n"));
}

#[tokio::test]
async fn port_allocation_claims_and_releases() {
    let a = sunshine::allocate_base_port().await.unwrap();
    let b = sunshine::allocate_base_port().await.unwrap();
    assert!(!sunshine::families_overlap(a, b));
    sunshine::release_base_port(a);
    sunshine::release_base_port(b);
}

#[test]
fn permission_state_rules() {
    use MacPermissionId::*;
    let p = |a, b| vec![ComputerUsePermission { id: ScreenRecording, granted: a }, ComputerUsePermission { id: Accessibility, granted: b }];
    let s = permissions::state_from_read("darwin", p(true, false), false, false);
    assert_eq!(s.status, ComputerUseStatus::PermissionsRequired);
    assert_eq!(permissions::missing(&s), vec![Accessibility]);
    assert_eq!(permissions::state_from_read("darwin", p(true, true), false, true).status, ComputerUseStatus::RestartRequired);
    assert_eq!(permissions::state_from_read("linux", vec![], true, false).message.as_deref(), Some("status.computerUse.inputRefused"));
    assert_eq!(serde_json::to_value(permissions::initial_state("darwin", true, false)).unwrap()["status"], "driver-missing");
    assert_eq!(serde_json::to_value(permissions::initial_state("darwin", true, true)).unwrap()["permissions"][0]["id"], "screen-recording");
}

#[test]
fn lock_checks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("web-server"), "x").unwrap();
    let lock = lock::parse_lock(r#"{"remoteDesktop":{"recipeVersion":21,"targets":{"linux-x64":["sunshine","web-server"]},"releaseArtifacts":{"linux-x64":{"asset":"a.tgz","sha256":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}}}}"#).unwrap();
    assert_eq!(lock.check_present("linux-x64", dir.path()), vec![LockProblem::Missing { path: "sunshine".into() }]);
    assert!(matches!(lock.check_present("nope", dir.path())[0], LockProblem::UnknownTarget { .. }));
    let archive = dir.path().join("a.tgz");
    std::fs::write(&archive, "x").unwrap();
    assert!(lock.check_archive("linux-x64", &archive).is_empty());
    std::fs::write(&archive, "y").unwrap();
    assert!(matches!(lock.check_archive("linux-x64", &archive)[0], LockProblem::Mismatch { .. }));
}

#[cfg(unix)]
mod unix {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    /// Fake driver daemon: answers each line from a script; `None` closes the connection.
    async fn fake_daemon(path: std::path::PathBuf, replies: Vec<Option<&'static str>>) {
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let mut lines = BufReader::new(r).lines();
            for reply in replies {
                let Some(_request) = lines.next_line().await.unwrap() else { return };
                match reply {
                    Some(text) => w.write_all(format!("{text}\n").as_bytes()).await.unwrap(),
                    None => return,
                }
            }
            let _ = lines.next_line().await;
        });
    }

    #[tokio::test]
    async fn daemon_client_protocol() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("d.sock");
        fake_daemon(
            path.clone(),
            vec![
                Some(r#"{"ok":true,"result":{"structuredContent":{"windows":[1]}}}"#),
                Some(r#"{"ok":false,"error":"nope"}"#),
                Some("not json"),
                Some(r#"{"ok":true,"result":{"s":1}}"#),
                None,
            ],
        )
        .await;
        let p = path.to_string_lossy().into_owned();
        let client = DaemonClient::new(move || Some(p.clone()));
        assert_eq!(client.list_windows().await.unwrap(), json!({"windows":[1]}));
        assert!(matches!(client.sessions().await, Err(DaemonError::Refused(m)) if m == "nope"));
        assert!(matches!(client.sessions().await, Err(DaemonError::NoJson)));
        assert_eq!(client.sessions().await.unwrap(), json!({"s":1}));
        // Daemon closes: the request fails and the client drops the connection.
        assert!(client.sessions().await.is_err());
        client.close().await;
    }

    #[tokio::test]
    async fn daemon_client_not_running_and_timeout() {
        let client = DaemonClient::new(|| None);
        assert!(matches!(client.sessions().await, Err(DaemonError::NotRunning)));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let _hold = tokio::spawn(async move {
            let (_s, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        let p = path.to_string_lossy().into_owned();
        let client = DaemonClient::new(move || Some(p.clone()));
        assert!(matches!(client.sessions().await, Err(DaemonError::Timeout)));
    }

    /// Ignores the real program and runs a shell script instead.
    struct FakeSpawner(Vec<String>, std::sync::Mutex<usize>);
    impl Spawner for FakeSpawner {
        fn spawn(&self, _spec: &SpawnSpec) -> std::io::Result<tokio::process::Child> {
            let mut n = self.1.lock().unwrap();
            let script = self.0[(*n).min(self.0.len() - 1)].clone();
            *n += 1;
            tokio::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true)
                .spawn()
        }
    }

    fn options(dir: &std::path::Path) -> LaunchOptions {
        LaunchOptions {
            paths: RuntimePaths { sunshine: "/fake/sunshine".into(), moonlight_web_server: "/fake/web-server".into(), moonlight_streamer: "/fake/streamer".into() },
            state_dir: dir.to_path_buf(),
            platform: "linux".into(),
            username: "u".into(),
            password: "pw".into(),
            header: "X-CodeBot-Remote-SECRET".into(),
            pairing_name: "pair".into(),
            ice_token: "tok".into(),
            ice_endpoint: "http://127.0.0.1:1/ice".into(),
            selected_display_id: None,
            extra_env: Default::default(),
            software_encoder: false,
            ready_timeout: Duration::from_millis(600),
            poll: Duration::from_millis(20),
        }
    }

    #[tokio::test]
    async fn launcher_starts_fakes_redacts_and_stops_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = Arc::new(FakeSpawner(vec!["echo sunshine up X-CodeBot-Remote-SECRET; sleep 30".into(), "echo moonlight up; sleep 30".into()], Default::default()));
        let (tx, mut rx) = mpsc::channel(64);
        let mut launcher = Launcher::new(options(dir.path()), spawner, Arc::new(|_| Box::pin(async { true })), tx);
        let running = launcher.start().await.unwrap();
        assert_eq!(running.webrtc.max - running.webrtc.min, 31);
        for file in ["sunshine.conf", "sunshine-apps.json", "sunshine-credentials.json", "moonlight-config.json", "codebot-ice-helper.sh"] {
            assert!(dir.path().join(file).exists(), "{file}");
        }
        let creds: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("sunshine-credentials.json")).unwrap()).unwrap();
        let salt = creds["salt"].as_str().unwrap();
        assert_eq!(creds["password"], sunshine::password_hash("pw", salt));
        let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.path().join("moonlight-config.json")).unwrap()).unwrap();
        assert_eq!(cfg["web_server"]["bind_address"], format!("127.0.0.1:{}", running.moonlight_port));
        let mut lines = vec![];
        while let Ok(Some(ProcEvent::Output { line, .. })) = tokio::time::timeout(Duration::from_millis(300), rx.recv()).await {
            lines.push(line);
        }
        assert!(lines.contains(&"sunshine up [REDACTED]".to_string()), "{lines:?}");
        assert!(lines.contains(&"moonlight up".to_string()));
        assert!(launcher.child_ended().is_none());
        launcher.stop(Duration::from_secs(2)).await;
        assert!(launcher.running().is_none());
    }

    #[tokio::test]
    async fn restart_sunshine_rewrites_the_display_and_keeps_the_ports() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = Arc::new(FakeSpawner(vec!["sleep 30".into()], Default::default()));
        let (tx, _rx) = mpsc::channel(64);
        let mut launcher = Launcher::new(options(dir.path()), spawner.clone(), Arc::new(|_| Box::pin(async { true })), tx);
        assert!(launcher.restart_sunshine(Some("2".into())).await.is_err(), "not running yet");
        let running = launcher.start().await.unwrap();
        assert!(!std::fs::read_to_string(dir.path().join("sunshine.conf")).unwrap().contains("output_name"));
        launcher.restart_sunshine(Some("2".into())).await.unwrap();
        let conf = std::fs::read_to_string(dir.path().join("sunshine.conf")).unwrap();
        assert!(conf.contains("output_name = 2"), "{conf}");
        assert!(conf.contains(&format!("port = {}", running.sunshine_base_port)));
        assert_eq!(*spawner.1.lock().unwrap(), 3, "sunshine, moonlight, sunshine again");
        assert_eq!(launcher.running(), Some(&running));
        launcher.stop(Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn software_encoder_marker_reaches_the_windows_config_only() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = Arc::new(FakeSpawner(vec!["sleep 30".into()], Default::default()));
        let (tx, _rx) = mpsc::channel(64);
        let mut opts = options(dir.path());
        opts.platform = "win32".into();
        opts.software_encoder = true;
        let mut launcher = Launcher::new(opts, spawner, Arc::new(|_| Box::pin(async { true })), tx);
        launcher.start().await.unwrap();
        assert!(std::fs::read_to_string(dir.path().join("sunshine.conf")).unwrap().contains("encoder = software"));
        launcher.stop(Duration::from_secs(2)).await;
    }

    #[tokio::test]
    async fn launcher_retries_three_times_then_fails() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = Arc::new(FakeSpawner(vec!["sleep 30".into()], Default::default()));
        let (tx, _rx) = mpsc::channel(64);
        let mut launcher = Launcher::new(options(dir.path()), spawner.clone(), Arc::new(|_| Box::pin(async { false })), tx);
        let error = launcher.start().await.unwrap_err();
        assert!(error.to_string().starts_with("sunshine did not start"), "{error}");
        assert_eq!(*spawner.1.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn launcher_reports_windows_capture_denied() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = Arc::new(FakeSpawner(vec!["echo 'DuplicateOutput() test failed [0x80070005]'; sleep 30".into()], Default::default()));
        let (tx, _rx) = mpsc::channel(64);
        let mut opts = options(dir.path());
        opts.ready_timeout = Duration::from_secs(3);
        let mut launcher = Launcher::new(opts, spawner.clone(), Arc::new(|_| Box::pin(async { false })), tx);
        assert!(matches!(launcher.start().await, Err(sunshine::RemoteError::WindowsCaptureDenied)));
        assert_eq!(*spawner.1.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn sunshine_exit_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let spawner = Arc::new(FakeSpawner(vec!["exit 3".into()], Default::default()));
        let (tx, _rx) = mpsc::channel(64);
        let mut launcher = Launcher::new(options(dir.path()), spawner, Arc::new(|_| Box::pin(async { false })), tx);
        let error = launcher.start().await.unwrap_err();
        assert!(error.to_string().contains("exited"), "{error}");
    }
}

mod host_wiring {
    use codebot_remote::host::{Host, Request};
    use serde_json::json;
    use tokio::sync::mpsc;

    async fn call(host: &Host, id: u32, method: &str, params: serde_json::Value) -> serde_json::Value {
        host.respond(Request { id: json!(id), method: method.into(), params }).await
    }

    #[tokio::test]
    async fn rest_methods_need_a_running_runtime_and_supervision_needs_setup() {
        let (tx, _rx) = mpsc::channel(8);
        let host = Host::new(tx);
        for method in ["remote.setup", "remote.bootstrap", "remote.displays", "remote.switchDisplay"] {
            let reply = call(&host, 1, method, json!({ "displayId": "x" })).await;
            assert_eq!(reply["error"]["code"], "NOT_RUNNING", "{method}");
        }
        assert_eq!(call(&host, 2, "remote.test", json!({ "action": "bogus" })).await["error"]["code"], "INVALID_PARAMS");
        assert_eq!(call(&host, 3, "cua.state", json!({})).await["error"]["code"], "NOT_SUPERVISING");
        let reply = call(&host, 4, "cua.supervise", json!({ "executable": null, "endpoint": { "kind": "unix-socket", "directory": "/tmp/never" }, "platform": "darwin", "hostBundleId": "h" })).await;
        assert_eq!(reply["result"]["state"]["status"], "driver-missing");
        let reply = call(&host, 5, "cua.state", json!({})).await;
        assert_eq!(reply["result"]["state"]["message"], "status.computerUse.driverMissing");
        host.shutdown().await;
    }
}
