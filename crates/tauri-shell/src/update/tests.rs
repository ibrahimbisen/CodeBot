//! The rules of `update-service.ts`, `idle-restart.ts`, `requested-update.ts` and `update-readiness.ts` with a fake
//! updater and a fake app, on tokio's paused clock (the timers run without waiting).
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

const REPO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

fn source(path: &str) -> String {
    std::fs::read_to_string(format!("{REPO}/{path}")).unwrap_or_else(|error| panic!("{path}: {error}"))
}

/// What the fake updater answers.
#[derive(Clone)]
enum Answer<T> {
    Ok(T),
    Fail(BackendError),
    FailAfter(Duration, BackendError),
    Hang,
}

#[derive(Default)]
struct FakeState {
    checks: VecDeque<Answer<Option<String>>>,
    downloads: VecDeque<Answer<Vec<f64>>>,
    installs: VecDeque<Answer<()>>,
    check_calls: usize,
    download_calls: usize,
    install_calls: usize,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<FakeState>>);

impl Fake {
    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.0.lock().unwrap()
    }
    fn found(&self, version: Option<&str>) -> &Self {
        self.state().checks.push_back(Answer::Ok(version.map(str::to_owned)));
        self
    }
    fn check_answer(&self, answer: Answer<Option<String>>) -> &Self {
        self.state().checks.push_back(answer);
        self
    }
    fn download_answer(&self, answer: Answer<Vec<f64>>) -> &Self {
        self.state().downloads.push_back(answer);
        self
    }
    fn install_answer(&self, answer: Answer<()>) -> &Self {
        self.state().installs.push_back(answer);
        self
    }
}

async fn answer<T>(answer: Option<Answer<T>>, default: T) -> Result<T, BackendError> {
    match answer {
        None => Ok(default),
        Some(Answer::Ok(value)) => Ok(value),
        Some(Answer::Fail(error)) => Err(error),
        Some(Answer::FailAfter(delay, error)) => {
            tokio::time::sleep(delay).await;
            Err(error)
        }
        Some(Answer::Hang) => std::future::pending().await,
    }
}

impl Backend for Fake {
    async fn check(&self) -> Result<Option<String>, BackendError> {
        let next = {
            let mut state = self.state();
            state.check_calls += 1;
            state.checks.pop_front()
        };
        answer(next, None).await
    }

    async fn download(&self, progress: &(dyn Fn(f64) + Sync)) -> Result<(), BackendError> {
        let next = {
            let mut state = self.state();
            state.download_calls += 1;
            state.downloads.pop_front()
        };
        let steps = answer(next, vec![50.0]).await?;
        for step in steps {
            progress(step);
        }
        Ok(())
    }

    async fn install(&self) -> Result<(), BackendError> {
        let next = {
            let mut state = self.state();
            state.install_calls += 1;
            state.installs.pop_front()
        };
        answer(next, ()).await
    }
}

#[derive(Default)]
struct FakeHost {
    statuses: Mutex<Vec<Status>>,
    preferences: Mutex<Vec<Preference>>,
    readiness: Mutex<ReadinessInput>,
    siblings: Mutex<Option<Result<Vec<Sibling>, String>>>,
    before_install: AtomicUsize,
    failed_installs: AtomicUsize,
    relaunches: AtomicUsize,
    holds: AtomicUsize,
    releases: AtomicUsize,
    random: Mutex<f64>,
}

impl FakeHost {
    fn work(&self, reasons: &[&str]) {
        self.readiness.lock().unwrap().agent_work = reasons.iter().map(|reason| (*reason).to_owned()).collect();
    }
    fn phases(&self) -> Vec<Phase> {
        let mut phases: Vec<Phase> = Vec::new();
        for status in self.statuses.lock().unwrap().iter() {
            if phases.last() != Some(&status.phase) {
                phases.push(status.phase);
            }
        }
        phases
    }
}

impl Host for FakeHost {
    fn status_changed(&self, status: &Status) {
        self.statuses.lock().unwrap().push(status.clone());
    }
    fn preference_changed(&self, preference: &Preference) {
        self.preferences.lock().unwrap().push(*preference);
    }
    fn readiness(&self) -> BoxFuture<'_, ReadinessInput> {
        let input = self.readiness.lock().unwrap().clone();
        Box::pin(async move { input })
    }
    fn before_install(&self) -> BoxFuture<'_, Result<(), String>> {
        self.before_install.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(()) })
    }
    fn install_failed(&self) {
        self.failed_installs.fetch_add(1, Ordering::SeqCst);
    }
    fn siblings(&self) -> BoxFuture<'_, Result<Vec<Sibling>, String>> {
        let answer = self.siblings.lock().unwrap().clone().unwrap_or(Ok(Vec::new()));
        Box::pin(async move { answer })
    }
    fn relaunch(&self) {
        self.relaunches.fetch_add(1, Ordering::SeqCst);
    }
    fn hold_routines(&self) {
        self.holds.fetch_add(1, Ordering::SeqCst);
    }
    fn release_routines(&self) {
        self.releases.fetch_add(1, Ordering::SeqCst);
    }
    fn random(&self) -> f64 {
        *self.random.lock().unwrap()
    }
}

struct Rig {
    updates: Updates<Fake>,
    fake: Fake,
    host: Arc<FakeHost>,
    dir: tempfile::TempDir,
}

fn options(dir: &Path) -> Options {
    Options {
        current_version: "1.0.0".into(),
        platform: "darwin",
        unsupported_message: text::UNSUPPORTED,
        preference_file: dir.join(PREFERENCE_FILE),
        log_directory: Some(dir.join("logs").join("update")),
        install_record: Some(dir.join(INSTALL_RECORD_FILE)),
        routine_hold_file: Some(dir.join(ROUTINE_HOLD_FILE)),
        app_bundle: None,
        app_image: None,
        current_uid: Some(501),
        timing: Timing::default(),
    }
}

fn rig_with(preference: Preference, change: impl FnOnce(&mut Options, &Path)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut options = options(dir.path());
    change(&mut options, dir.path());
    let fake = Fake::default();
    let host = Arc::new(FakeHost::default());
    let updates = Updates::new(Some(fake.clone()), host.clone(), preference, options);
    Rig { updates, fake, host, dir }
}

fn rig(preference: Preference) -> Rig {
    rig_with(preference, |_, _| {})
}

fn manual() -> Preference {
    Preference { auto_download: false, ..Preference::default() }
}

/// Lets the spawned work and the due timers run (the clock is paused, so this takes no real time).
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(1)).await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

async fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..2_000 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("never happened: {what}");
}

/// Started with a feed, and an update `version` downloaded and ready.
async fn ready(rig: &Rig, version: &str) {
    rig.updates.start(true);
    rig.fake.found(Some(version));
    assert_eq!(rig.updates.check().await.phase, Phase::Available);
    assert_eq!(rig.updates.download().await.phase, Phase::Ready);
}

#[test]
fn the_texts_are_the_english_catalog() {
    let catalog = source("packages/i18n/src/messages/en/error/update.ts")
        + &source("packages/i18n/src/messages/en/error/appUpdate.ts");
    let flat = catalog.split_whitespace().collect::<Vec<_>>().join(" ");
    let entry = |key: &str| -> String {
        let start = flat.find(&format!("\"{key}\":")).unwrap_or_else(|| panic!("{key} missing")) + key.len() + 3;
        let rest = flat[start..].trim_start().strip_prefix('"').unwrap();
        rest[..rest.find("\",").unwrap()].to_owned()
    };
    for (key, value) in [
        ("error.update.unsupported", text::UNSUPPORTED),
        ("error.update.notReady", text::NOT_READY),
        ("error.update.restartFailed", text::RESTART_FAILED),
        ("error.update.downloadStalled", text::DOWNLOAD_STALLED),
        ("error.update.installFailed", text::INSTALL_FAILED),
        ("error.update.notInstalled", text::NOT_INSTALLED),
        ("error.update.downloadFailed", text::DOWNLOAD_FAILED),
        ("error.update.signatureNotConfirmed", text::SIGNATURE_NOT_CONFIRMED),
        ("error.update.checkFailed", text::CHECK_FAILED),
        ("error.update.checkStalled", text::CHECK_STALLED),
        ("error.update.checkOffline", text::CHECK_OFFLINE),
        ("error.update.checkUnavailable", text::CHECK_UNAVAILABLE),
        ("error.update.checkNoRelease", text::CHECK_NO_RELEASE),
        ("error.update.managedByNix", text::MANAGED_BY_NIX),
        ("error.update.siblingSession", text::SIBLING_SESSION),
        ("error.update.siblingSessionSameAccount", text::SIBLING_SESSION_SAME_ACCOUNT),
        ("error.update.siblingCheckFailed", text::SIBLING_CHECK_FAILED),
        ("error.update.readOnlyLocation", text::READ_ONLY_LOCATION),
        ("error.update.appImageMissing", text::APP_IMAGE_MISSING),
        ("error.update.appImageReadOnly", text::APP_IMAGE_READ_ONLY),
        ("error.update.remoteDisabled", text::REMOTE_DISABLED),
        ("error.update.restartStarted", text::RESTART_STARTED),
        ("error.update.alreadyRestarting", text::ALREADY_RESTARTING),
        ("error.appUpdate.noServer", text::NO_SERVER),
    ] {
        assert_eq!(entry(key), value, "{key}");
    }
    let inputs = source("src/main/ipc/app-inputs.ts");
    assert!(inputs.contains(&format!("\"{}\"", text::PREFERENCE_REQUIRED)));
    assert!(inputs.contains(&format!("\"{}\"", text::TARGET_REQUIRED)));
}

#[test]
fn the_times_and_file_names_are_electrons() {
    let service = source("src/main/update-service.ts");
    for line in [
        "const UPDATE_FIRST_CHECK_DELAY_MS = 12_000;",
        "const UPDATE_CHECK_INTERVAL_MS = 60 * 60 * 1_000;",
        "const MAX_LOG_BYTES = 1024 * 1024;",
        "const MAX_DIAGNOSTIC_EVENTS = 20;",
        "export const UPDATE_INSTALL_TIMEOUT_MS = 300_000;",
        "checking: 90_000,",
        "downloading: 120_000,",
    ] {
        assert!(service.contains(line), "{line}");
    }
    let requested = source("src/main/requested-update.ts");
    for line in [
        "const DEFAULT_POLL_MS = 5_000;",
        "const DEFAULT_GRACE_MS = 1_000;",
        "const AUTOMATIC_RESTART_SPREAD_MS = 30 * 60 * 1000;",
    ] {
        assert!(requested.contains(line), "{line}");
    }
    assert!(source("src/main/idle-restart.ts").contains("const DEFAULT_POLL_MS = 5_000;"));
    let timing = Timing::default();
    assert_eq!(timing.initial_check, Duration::from_millis(12_000));
    assert_eq!(timing.check_interval, Duration::from_secs(3_600));
    assert_eq!(timing.check_timeout, Duration::from_millis(90_000));
    assert_eq!(timing.download_stall, Duration::from_millis(120_000));
    assert_eq!(timing.install_timeout, Duration::from_millis(300_000));
    assert_eq!((timing.poll, timing.grace), (Duration::from_millis(5_000), Duration::from_millis(1_000)));
    assert_eq!(timing.automatic_spread, Duration::from_secs(30 * 60));
    assert_eq!((MAX_LOG_BYTES, MAX_DIAGNOSTIC_EVENTS), (1024 * 1024, 20));
    assert!(source("src/main/update-install-guard.ts").contains(&format!("\"{INSTALL_RECORD_FILE}\"")));
    assert!(source("src/main/routine-hold-file.ts").contains(&format!("\"{ROUTINE_HOLD_FILE}\"")));
}

#[test]
fn the_inputs_are_checked_as_in_electron() {
    assert_eq!(
        parse_preference_change(&json!({ "autoInstall": true })).unwrap(),
        PreferenceChange { auto_install: Some(true), ..PreferenceChange::default() }
    );
    for bad in [json!(null), json!([]), json!({}), json!({ "autoDownload": "yes" }), json!({ "autoInstall": null })] {
        assert_eq!(parse_preference_change(&bad).unwrap_err(), text::PREFERENCE_REQUIRED, "{bad}");
    }
    assert_eq!(parse_idle_target(&json!("update")).unwrap(), IdleTarget::Update);
    assert_eq!(parse_idle_target(&json!("relaunch")).unwrap(), IdleTarget::Relaunch);
    assert_eq!(parse_idle_target(&json!("now")).unwrap_err(), text::TARGET_REQUIRED);
}

#[test]
fn the_readiness_lists_what_a_restart_would_stop() {
    let readiness = check_restart_readiness(ReadinessInput {
        agent_work: vec!["agent:a".into()],
        host_blockers: vec!["host".into()],
        active_browser_controls: 1,
        active_file_transfers: true,
        voice_in_use: true,
        terminal_command: true,
        updater_busy: true,
        initialization_pending: true,
    });
    assert!(!readiness.safe_to_restart);
    assert_eq!(
        readiness.reasons,
        [
            "agent:a",
            "host",
            "browser-control",
            "file-transfer",
            "voice",
            "terminal",
            "update-operation",
            "initialization"
        ]
    );
    assert!(check_restart_readiness(ReadinessInput::default()).safe_to_restart);
    for terminal_command in [false, true] {
        let input = ReadinessInput { host_blockers: vec!["terminal".into()], terminal_command, ..ReadinessInput::default() };
        assert_eq!(check_restart_readiness(input).reasons, ["terminal"]);
    }
    let ts = source("src/main/update-readiness.ts");
    for reason in ["\"browser-control\"", "\"file-transfer\"", "\"update-operation\"", "\"initialization\""] {
        assert!(ts.contains(reason), "{reason}");
    }
}

#[test]
fn check_failures_get_electrons_texts() {
    let failure = |code: Option<&str>, status: Option<u16>, message: &str| BackendError {
        message: message.into(),
        code: code.map(str::to_owned),
        status,
    };
    assert_eq!(describe_check_failure(&failure(Some("ENOTFOUND"), None, "")), text::CHECK_OFFLINE);
    assert_eq!(describe_check_failure(&failure(None, None, "net::ERR_INTERNET_DISCONNECTED")), text::CHECK_OFFLINE);
    assert_eq!(
        describe_check_failure(&failure(Some("ERR_UPDATER_CHANNEL_FILE_NOT_FOUND"), Some(404), "")),
        text::CHECK_NO_RELEASE
    );
    assert_eq!(describe_check_failure(&failure(None, Some(503), "")), text::CHECK_UNAVAILABLE);
    assert_eq!(describe_check_failure(&failure(None, Some(429), "")), text::CHECK_UNAVAILABLE);
    assert_eq!(
        describe_check_failure(&failure(Some("ERR_UPDATER_LATEST_VERSION_NOT_FOUND"), None, "")),
        text::CHECK_UNAVAILABLE
    );
    assert_eq!(describe_check_failure(&failure(None, Some(403), "nope")), text::CHECK_FAILED);
    let ts = source("src/main/update-service.ts");
    for code in OFFLINE_ERROR_CODES.iter().chain(NO_RELEASE_ERROR_CODES.iter()) {
        assert!(ts.contains(&format!("\"{code}\"")), "{code}");
    }
}

#[tokio::test(start_paused = true)]
async fn without_a_backend_or_a_feed_the_status_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    let host = Arc::new(FakeHost::default());
    let none: Updates<Fake> = Updates::new(None, host.clone(), Preference::default(), options(dir.path()));
    none.start(true);
    let status = none.check().await;
    assert_eq!(status.phase, Phase::Unsupported);
    assert_eq!(status.message.as_deref(), Some(text::UNSUPPORTED));
    assert_eq!(
        serde_json::to_value(&status).unwrap(),
        json!({
            "phase": "unsupported",
            "currentVersion": "1.0.0",
            "availableVersion": null,
            "progress": null,
            "checkedAt": null,
            "message": text::UNSUPPORTED,
            "errorCode": null,
        })
    );

    let rig = rig(Preference::default());
    rig.updates.start(false);
    let status = rig.updates.check().await;
    assert_eq!((status.phase, status.message.as_deref()), (Phase::Unsupported, Some(text::NO_SERVER)));
    assert_eq!(rig.fake.state().check_calls, 0);
    // The first check runs 12 s after a feed is set.
    rig.updates.set_feed(true);
    assert_eq!(rig.updates.status().phase, Phase::Idle);
    settle().await;
    assert_eq!(rig.fake.state().check_calls, 1);
    assert_eq!(rig.updates.status().phase, Phase::UpToDate);
}

#[tokio::test(start_paused = true)]
async fn a_restart_does_not_wait_for_agents_that_do_not_answer() {
    let asked = tokio::time::Instant::now();
    assert!(answered_work(std::future::pending()).await.is_empty());
    assert!(asked.elapsed() < WORK_ANSWER_LIMIT * 2);
    assert_eq!(answered_work(async { vec!["agent-turn".to_owned()] }).await, ["agent-turn"]);
}

#[tokio::test(start_paused = true)]
async fn the_first_check_runs_after_12_seconds_then_every_hour() {
    let rig = rig(manual());
    rig.updates.start(true);
    assert_eq!(rig.updates.status().phase, Phase::Idle);
    tokio::time::sleep(Duration::from_millis(11_900)).await;
    assert_eq!(rig.fake.state().check_calls, 0);
    tokio::time::sleep(Duration::from_millis(200)).await;
    settle().await;
    assert_eq!(rig.fake.state().check_calls, 1);
    tokio::time::sleep(Duration::from_secs(3_600)).await;
    settle().await;
    assert_eq!(rig.fake.state().check_calls, 2);
}

#[tokio::test(start_paused = true)]
async fn a_download_sends_one_event_for_each_whole_percent() {
    let rig = rig(Preference::default());
    rig.updates.start(true);
    let chunks: Vec<f64> = (0..5_000).map(|chunk| f64::from(chunk) * 0.02).collect();
    rig.fake.found(Some("1.1.0")).download_answer(Answer::Ok(chunks));
    rig.updates.check().await;
    wait_until("ready", || rig.updates.status().phase == Phase::Ready).await;
    let progress: Vec<Option<u32>> = rig
        .host
        .statuses
        .lock()
        .unwrap()
        .iter()
        .filter(|status| status.phase == Phase::Downloading)
        .map(|status| status.progress)
        .collect();
    let expected: Vec<Option<u32>> = std::iter::once(None).chain((0..=100).map(Some)).collect();
    assert_eq!(progress, expected);
}

#[tokio::test(start_paused = true)]
async fn a_found_update_downloads_in_percent_and_is_ready() {
    let rig = rig(Preference::default());
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0")).download_answer(Answer::Ok(vec![12.4, 99.6, 130.0]));
    let status = rig.updates.check().await;
    assert_eq!(status.phase, Phase::Available);
    assert_eq!(status.available_version.as_deref(), Some("1.1.0"));
    wait_until("ready", || rig.updates.status().phase == Phase::Ready).await;
    let progress: Vec<Option<u32>> = rig
        .host
        .statuses
        .lock()
        .unwrap()
        .iter()
        .filter(|status| status.phase == Phase::Downloading)
        .map(|status| status.progress)
        .collect();
    assert_eq!(progress, [None, Some(12), Some(100)]);
    let status = rig.updates.status();
    assert_eq!(status.progress, Some(100));
    assert_eq!(status.available_version.as_deref(), Some("1.1.0"));
    assert_eq!(
        rig.host.phases(),
        [Phase::Checking, Phase::Available, Phase::Downloading, Phase::Ready]
    );
    // The diagnostics file has one line per status.
    let log = std::fs::read_to_string(rig.dir.path().join("logs/update/update.log")).unwrap();
    let first: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(first["phase"], "unsupported");
    assert!(log.lines().any(|line| line.contains("\"phase\":\"ready\"")));
}

#[tokio::test(start_paused = true)]
async fn without_auto_download_it_waits_and_up_to_date_clears_the_version() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0")).found(None);
    assert_eq!(rig.updates.check().await.phase, Phase::Available);
    settle().await;
    assert_eq!(rig.fake.state().download_calls, 0);
    let status = rig.updates.check().await;
    assert_eq!(status.phase, Phase::UpToDate);
    assert_eq!(status.available_version, None);
    assert!(status.checked_at.is_some());
}

#[tokio::test(start_paused = true)]
async fn failures_carry_their_code_and_text() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.fake.check_answer(Answer::Fail(BackendError { code: Some("ECONNREFUSED".into()), ..Default::default() }));
    let status = rig.updates.check().await;
    assert_eq!(status.phase, Phase::Error);
    assert_eq!(status.error_code, Some(FailureCode::CheckFailed));
    assert_eq!(status.message.as_deref(), Some(text::CHECK_OFFLINE));

    rig.fake.found(Some("1.1.0"));
    rig.fake.download_answer(Answer::Fail(BackendError {
        code: Some("ERR_UPDATER_INVALID_SIGNATURE".into()),
        ..Default::default()
    }));
    rig.updates.check().await;
    let status = rig.updates.download().await;
    assert_eq!(status.error_code, Some(FailureCode::DownloadFailed));
    assert_eq!(status.message.as_deref(), Some(text::SIGNATURE_NOT_CONFIRMED));
    // A failed download can be tried again; a plain failure has the plain text.
    rig.fake.download_answer(Answer::Fail("disk".into()));
    let status = rig.updates.download().await;
    assert_eq!(status.message.as_deref(), Some(text::DOWNLOAD_FAILED));
    assert_eq!(rig.updates.download().await.phase, Phase::Ready);
}

#[tokio::test(start_paused = true)]
async fn busy_phases_fail_after_their_time() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.fake.check_answer(Answer::Hang);
    let updates = rig.updates.clone();
    tokio::spawn(async move { updates.check().await });
    settle().await;
    assert_eq!(rig.updates.status().phase, Phase::Checking);
    tokio::time::sleep(Duration::from_millis(90_100)).await;
    let status = rig.updates.status();
    assert_eq!((status.phase, status.message.as_deref()), (Phase::Error, Some(text::CHECK_STALLED)));

    // A stalled check never answers, so the download stall is shown with a new app.
    let rig = self::rig(manual());
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0")).download_answer(Answer::Hang);
    rig.updates.check().await;
    let updates = rig.updates.clone();
    tokio::spawn(async move { updates.download().await });
    settle().await;
    assert_eq!(rig.updates.status().phase, Phase::Downloading);
    tokio::time::sleep(Duration::from_millis(120_100)).await;
    settle().await;
    let status = rig.updates.status();
    assert_eq!((status.error_code, status.message.as_deref()), (Some(FailureCode::DownloadFailed), Some(text::DOWNLOAD_STALLED)));
    // The stalled download was stopped, so a new one can start.
    assert_eq!(rig.updates.download().await.phase, Phase::Ready);
}

#[tokio::test(start_paused = true)]
async fn a_check_while_checking_answers_with_the_status() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0"));
    rig.fake.state().checks.push_front(Answer::Hang);
    let updates = rig.updates.clone();
    tokio::spawn(async move { updates.check().await });
    settle().await;
    // A check while one runs answers with the busy status and does not ask again.
    assert_eq!(rig.updates.check().await.phase, Phase::Checking);
    assert_eq!(rig.fake.state().check_calls, 1);
}

#[tokio::test(start_paused = true)]
async fn a_check_while_ready_takes_a_newer_release() {
    let rig = rig(Preference::default());
    ready(&rig, "1.1.0").await;
    rig.fake.found(Some("1.1.0"));
    assert_eq!(rig.updates.check().await.available_version.as_deref(), Some("1.1.0"));
    assert_eq!(rig.updates.status().phase, Phase::Ready);
    rig.fake.found(Some("1.2.0"));
    let status = rig.updates.check().await;
    assert_eq!((status.phase, status.available_version.as_deref()), (Phase::Available, Some("1.2.0")));
    wait_until("ready", || rig.updates.status().phase == Phase::Ready).await;
    assert_eq!(rig.updates.status().available_version.as_deref(), Some("1.2.0"));
}

#[tokio::test(start_paused = true)]
async fn the_hourly_check_keeps_a_fresh_download_and_replaces_an_old_one() {
    let rig = rig(Preference::default());
    ready(&rig, "1.1.0").await;
    let checks = rig.fake.state().check_calls;
    rig.fake.found(Some("1.2.0"));
    tokio::time::sleep(Duration::from_secs(11 * 60 * 60)).await;
    settle().await;
    assert_eq!(rig.updates.status().available_version.as_deref(), Some("1.1.0"));
    assert_eq!(rig.fake.state().check_calls, checks);
    tokio::time::sleep(Duration::from_secs(2 * 60 * 60)).await;
    wait_until("replaced", || rig.updates.status().available_version.as_deref() == Some("1.2.0")).await;
    wait_until("ready", || rig.updates.status().phase == Phase::Ready).await;
}

#[test]
fn only_the_installers_of_the_updater_are_removed() {
    let temp = tempfile::tempdir().unwrap();
    let folder = |name: &str, files: &[&str]| {
        let path = temp.path().join(name);
        std::fs::create_dir(&path).unwrap();
        for file in files {
            std::fs::write(path.join(file), b"x").unwrap();
        }
        path
    };
    let old = folder("CodeBot-0.81.40-updater-aB3xYz", &["CodeBot-0.81.40-installer.exe"]);
    let kept = [
        folder("CodeBot-0.81.41-updater-aB3xYz", &["CodeBot-0.81.41-installer.exe", "notes.txt"]),
        folder("CodeBot-0.81.42-updater-aB3xYz", &["notes.txt"]),
        folder("CodeBot-notes-updater-aB3xYz", &["CodeBot-notes-installer.exe"]),
        folder("Other-0.81.40-updater-aB3xYz", &["Other-0.81.40-installer.exe"]),
        folder("CodeBot-0.81.40", &["CodeBot-0.81.40-installer.exe"]),
    ];
    assert_eq!(remove_old_installers(temp.path(), "CodeBot", Duration::from_secs(3_600)), 0);
    assert_eq!(remove_old_installers(temp.path(), "CodeBot", Duration::ZERO), 1);
    assert!(!old.exists());
    assert!(kept.iter().all(|path| path.exists()));
}

#[tokio::test(start_paused = true)]
async fn install_needs_a_ready_update_and_hands_over() {
    let rig = rig(manual());
    rig.updates.start(true);
    assert_eq!(rig.updates.install().await.unwrap_err(), text::NOT_READY);
    ready(&rig, "1.1.0").await;
    let status = rig.updates.install().await.unwrap();
    assert_eq!((status.phase, status.progress), (Phase::Installing, Some(100)));
    assert_eq!(rig.host.before_install.load(Ordering::SeqCst), 1);
    assert_eq!(rig.fake.state().install_calls, 1);
    // macOS keeps the install record, so the next start can tell when the update did not install.
    let record: Value =
        serde_json::from_str(&std::fs::read_to_string(rig.dir.path().join(INSTALL_RECORD_FILE)).unwrap()).unwrap();
    assert_eq!(record, json!({ "fromVersion": "1.0.0", "targetVersion": "1.1.0" }));
    // A second install meets the busy updater: the restart when idle refuses it (as Electron's handler).
    assert_eq!(rig.updates.install().await.unwrap_err(), text::ALREADY_RESTARTING);
    // Checks stop once the install started.
    rig.updates.check().await;
    assert_eq!(rig.fake.state().check_calls, 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_install_reports_the_restart_failure() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    rig.fake.install_answer(Answer::Fail("locked".into()));
    assert_eq!(rig.updates.install().await.unwrap_err(), text::RESTART_FAILED);
    let status = rig.updates.status();
    assert_eq!((status.error_code, status.message.as_deref()), (Some(FailureCode::InstallFailed), Some(text::INSTALL_FAILED)));
    assert_eq!(rig.host.failed_installs.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_install_that_fails_late_lets_the_next_update_install() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    rig.fake.install_answer(Answer::FailAfter(Duration::from_secs(400), "cancelled".into()));
    let updates = rig.updates.clone();
    let install = tokio::spawn(async move { updates.install().await });
    tokio::time::sleep(Duration::from_secs(301)).await;
    settle().await;
    assert_eq!(rig.updates.status().error_code, Some(FailureCode::InstallFailed));
    assert_eq!(rig.host.failed_installs.load(Ordering::SeqCst), 0);
    install.await.unwrap().unwrap();
    assert_eq!(rig.host.failed_installs.load(Ordering::SeqCst), 1);
    rig.fake.found(Some("1.1.0"));
    assert_eq!(rig.updates.check().await.phase, Phase::Available);
    assert_eq!(rig.updates.download().await.phase, Phase::Ready);
    assert_eq!(rig.updates.install().await.unwrap().phase, Phase::Installing);
    assert_eq!(rig.fake.state().install_calls, 2);
}

#[tokio::test(start_paused = true)]
async fn the_last_restart_that_did_not_install_is_told() {
    let rig = rig_with(manual(), |_, dir| {
        std::fs::write(dir.join(INSTALL_RECORD_FILE), r#"{"fromVersion":"1.0.0","targetVersion":"1.1.0"}"#).unwrap();
    });
    ready(&rig, "1.1.0").await;
    assert_eq!(rig.updates.status().message.as_deref(), Some(text::NOT_INSTALLED));
    // A record of an older run goes away.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(INSTALL_RECORD_FILE);
    std::fs::write(&path, r#"{"fromVersion":"0.9.0","targetVersion":"1.0.0"}"#).unwrap();
    assert_eq!(read_not_installed(&path, "1.0.0"), None);
    assert!(!path.exists());
}

#[tokio::test(start_paused = true)]
async fn other_sessions_and_bad_locations_refuse_the_install() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    *rig.host.siblings.lock().unwrap() = Some(Ok(vec![Sibling { pid: 7, uid: 501 }]));
    assert_eq!(rig.updates.install().await.unwrap_err(), text::SIBLING_SESSION_SAME_ACCOUNT);
    *rig.host.siblings.lock().unwrap() = Some(Ok(vec![Sibling { pid: 7, uid: 502 }]));
    assert_eq!(rig.updates.install().await.unwrap_err(), text::SIBLING_SESSION);
    *rig.host.siblings.lock().unwrap() = Some(Err(text::SIBLING_CHECK_FAILED.into()));
    assert_eq!(rig.updates.install().await.unwrap_err(), text::SIBLING_CHECK_FAILED);
    assert_eq!(rig.updates.status().phase, Phase::Ready);
    assert_eq!(rig.fake.state().install_calls, 0);

    assert_eq!(
        install_location_problem("darwin", Some(Path::new("/private/var/folders/x/AppTranslocation/1/d/OpenBot Code.app")), None),
        Some(LocationProblem::ReadOnlyVolume)
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(install_location_problem("darwin", Some(dir.path()), None), None);
    assert_eq!(
        install_location_problem("linux", None, Some(&dir.path().join("gone.AppImage"))),
        Some(LocationProblem::AppImageMissing)
    );
    let image = dir.path().join("CodeBot.AppImage");
    std::fs::write(&image, "").unwrap();
    assert_eq!(install_location_problem("linux", None, Some(&image)), None);
    assert_eq!(install_location_problem("win32", None, Some(&dir.path().join("gone"))), None);
}

#[test]
fn siblings_are_the_other_processes_of_this_executable() {
    let exe = "/Applications/OpenBot Code.app/Contents/MacOS/OpenBot Code";
    let output = format!(
        "  1 0 0 /sbin/launchd\n  42 1 501 {exe}\n  43 1 502 {exe} --hidden\n  44 1 501 {exe}\n 45 1 501 {exe} Helper\nbad line\n"
    );
    assert_eq!(
        parse_siblings(&output, exe, 44),
        [Sibling { pid: 42, uid: 501 }, Sibling { pid: 43, uid: 502 }, Sibling { pid: 45, uid: 501 }]
    );
    assert!(parse_siblings(&output, " ", 1).is_empty());
}

#[test]
fn a_server_on_this_computer_does_not_stop_an_update() {
    let exe = "/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell";
    let processes = format!(
        "    1     0     0 /sbin/launchd\n   44     1   501 {exe}\n  108    44   501 {exe}\n  109   108   501 {exe}\n  110    44   501 /bin/zsh\n"
    );
    assert_eq!(parse_siblings(&processes, exe, 44), []);
    let other = format!("{processes}  200     1   502 {exe}\n  201   200   502 {exe}\n");
    assert_eq!(
        parse_siblings(&other, exe, 44),
        [Sibling { pid: 200, uid: 502 }, Sibling { pid: 201, uid: 502 }]
    );
}

#[test]
fn the_restart_watcher_does_not_stop_an_update() {
    let exe = "/Applications/CodeBot.app/Contents/MacOS/codebot-tauri-shell";
    let flag = codebot_restart_guard::WATCHER_FLAG;
    let processes = format!("   44     1   501 {exe}\n  90     1   501 {exe} {flag} /Users/a/Library/Application Support/CodeBot\n");
    assert_eq!(parse_siblings(&processes, exe, 44), []);
    let waiting = codebot_restart_guard::BACKGROUND_ARGUMENT;
    let own = format!("{processes}  91     1   501 {exe} {waiting}\n");
    assert_eq!(parse_siblings(&own, exe, 44), []);
    let someone = format!("{processes}  92     1   502 {exe} {waiting}\n");
    assert_eq!(parse_siblings(&someone, exe, 44), [Sibling { pid: 92, uid: 502 }]);
    let other = format!("{processes}  200     1   501 {exe} --hidden\n");
    assert_eq!(parse_siblings(&other, exe, 44), [Sibling { pid: 200, uid: 501 }]);
}

#[cfg(target_os = "macos")]
#[test]
fn a_child_of_this_process_is_not_another_copy_of_the_app() {
    let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap();
    let output = std::process::Command::new("/bin/ps").args(["-axww", "-o", "pid=,ppid=,uid=,command="]).output().unwrap();
    let output = String::from_utf8_lossy(&output.stdout).into_owned();
    let program = "/bin/sleep";
    let others = parse_siblings(&output, program, std::process::id());
    let seen_by_another = parse_siblings(&output, program, 1_000_000);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!others.iter().any(|sibling| sibling.pid == child.id()));
    assert!(seen_by_another.iter().any(|sibling| sibling.pid == child.id()));
}

#[tokio::test(start_paused = true)]
async fn install_with_work_waits_until_no_work_runs() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    rig.host.work(&["agent:writer", "agent:writer"]);
    let status = rig.updates.install().await.unwrap();
    assert_eq!(status.phase, Phase::Ready);
    assert_eq!(rig.host.holds.load(Ordering::SeqCst), 1);
    settle().await;
    let idle = rig.updates.status().idle_restart.unwrap();
    assert_eq!((idle.target, idle.waiting_for.clone()), (IdleTarget::Update, vec!["agent:writer".to_owned()]));
    assert_eq!(
        serde_json::to_value(&idle).unwrap(),
        json!({ "target": "update", "waitingFor": ["agent:writer"] })
    );
    // A second request keeps the one hold.
    rig.updates.restart_when_idle(IdleTarget::Update).unwrap();
    assert_eq!(rig.host.holds.load(Ordering::SeqCst), 1);
    assert_eq!(rig.fake.state().install_calls, 0);
    rig.host.work(&[]);
    tokio::time::sleep(Duration::from_secs(6)).await;
    settle().await;
    assert_eq!(rig.fake.state().install_calls, 1);
    assert_eq!(rig.updates.status().phase, Phase::Installing);
    // The hold is kept for the next start, not released.
    assert_eq!(rig.host.releases.load(Ordering::SeqCst), 0);
    let hold: Value =
        serde_json::from_str(&std::fs::read_to_string(rig.dir.path().join(ROUTINE_HOLD_FILE)).unwrap()).unwrap();
    assert_eq!(hold["version"], 1);
    assert!(hold["since"].as_str().unwrap().ends_with('Z'));
}

#[tokio::test(start_paused = true)]
async fn the_agent_start_alone_does_not_make_the_install_wait() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    rig.host.readiness.lock().unwrap().initialization_pending = true;
    assert_eq!(rig.updates.install().await.unwrap().phase, Phase::Installing);
}

#[tokio::test(start_paused = true)]
async fn the_restart_when_idle_can_be_cancelled_or_forced() {
    let rig = rig(manual());
    rig.updates.start(true);
    assert_eq!(rig.updates.restart_when_idle(IdleTarget::Update).unwrap_err(), text::NOT_READY);
    rig.host.work(&["agent:a"]);
    rig.updates.restart_when_idle(IdleTarget::Relaunch).unwrap();
    settle().await;
    assert_eq!(rig.updates.status().idle_restart.unwrap().waiting_for, ["agent:a"]);
    let status = rig.updates.cancel_idle_restart().unwrap();
    assert_eq!(status.idle_restart, None);
    assert_eq!(rig.host.releases.load(Ordering::SeqCst), 1);
    assert!(!rig.dir.path().join(ROUTINE_HOLD_FILE).exists());
    // Without a restart when idle, "restart now" changes nothing.
    rig.updates.restart_now().unwrap();
    assert_eq!(rig.host.relaunches.load(Ordering::SeqCst), 0);

    rig.updates.restart_when_idle(IdleTarget::Relaunch).unwrap();
    settle().await;
    rig.updates.restart_now().unwrap();
    settle().await;
    assert_eq!(rig.host.relaunches.load(Ordering::SeqCst), 1);
    assert_eq!(rig.updates.restart_when_idle(IdleTarget::Relaunch).unwrap_err(), text::ALREADY_RESTARTING);
    assert_eq!(rig.updates.cancel_idle_restart().unwrap_err(), text::ALREADY_RESTARTING);
}

#[tokio::test(start_paused = true)]
async fn a_failed_restart_when_idle_shows_its_error() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    rig.fake.install_answer(Answer::Fail("locked".into()));
    rig.updates.restart_when_idle(IdleTarget::Update).unwrap();
    settle().await;
    let idle = rig.updates.status().idle_restart.unwrap();
    assert_eq!(idle.error.as_deref(), Some(text::RESTART_FAILED));
    // The install failed after the hand-over: the hold stays for the next start.
    assert_eq!(rig.host.releases.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn auto_install_restarts_when_no_work_runs() {
    let rig = rig(Preference { auto_install: true, ..Preference::default() });
    *rig.host.random.lock().unwrap() = 0.0;
    rig.host.work(&["agent:a"]);
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0"));
    rig.updates.check().await;
    wait_until("scheduled", || rig.updates.status().scheduled_restart.is_some()).await;
    wait_until("waiting", || {
        rig.updates.status().scheduled_restart.is_some_and(|restart| restart.waiting_for == ["agent:a"])
    })
    .await;
    assert_eq!(
        serde_json::to_value(rig.updates.status().scheduled_restart).unwrap(),
        json!({ "requestedBy": null, "mode": "when-idle", "waitingFor": ["agent:a"] })
    );
    assert_eq!(rig.fake.state().install_calls, 0);
    rig.host.work(&[]);
    wait_until("installed", || rig.fake.state().install_calls == 1).await;
}

#[tokio::test(start_paused = true)]
async fn auto_install_waits_a_random_spread_and_a_cancel_declines_the_version() {
    let rig = rig(Preference { auto_install: true, ..Preference::default() });
    *rig.host.random.lock().unwrap() = 0.5;
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0"));
    rig.updates.check().await;
    wait_until("ready", || rig.updates.status().phase == Phase::Ready).await;
    tokio::time::sleep(Duration::from_secs(14 * 60)).await;
    assert!(rig.updates.status().scheduled_restart.is_none());
    rig.host.work(&["agent:a"]);
    tokio::time::sleep(Duration::from_secs(2 * 60)).await;
    wait_until("scheduled", || rig.updates.status().scheduled_restart.is_some()).await;
    let status = rig.updates.cancel_scheduled_restart().unwrap();
    assert_eq!(status.scheduled_restart, None);
    rig.host.work(&[]);
    tokio::time::sleep(Duration::from_secs(60 * 60)).await;
    assert_eq!(rig.fake.state().install_calls, 0);
}

#[tokio::test(start_paused = true)]
async fn a_required_update_is_downloaded_and_installed_when_no_work_runs() {
    let rig = rig(manual());
    *rig.host.random.lock().unwrap() = 0.9;
    rig.host.work(&["agent:a"]);
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0"));
    rig.updates.set_required_version(Some("1.0.5".into()));
    assert_eq!(serde_json::to_value(rig.updates.status()).unwrap()["requiredVersion"], json!("1.0.5"));
    assert_eq!(rig.host.statuses.lock().unwrap()[0].required_version.as_deref(), Some("1.0.5"));
    wait_until("waiting", || {
        rig.updates.status().scheduled_restart.is_some_and(|restart| restart.waiting_for == ["agent:a"])
    })
    .await;
    assert_eq!(rig.fake.state().download_calls, 1);
    assert_eq!(rig.fake.state().install_calls, 0);
    rig.host.work(&[]);
    wait_until("installed", || rig.fake.state().install_calls == 1).await;
    assert_eq!(rig.updates.status().required_version.as_deref(), Some("1.0.5"));
}

#[tokio::test(start_paused = true)]
async fn an_update_that_is_no_longer_required_waits_for_the_person_again() {
    let rig = rig(manual());
    rig.host.work(&["agent:a"]);
    ready(&rig, "1.1.0").await;
    assert!(rig.updates.status().scheduled_restart.is_none());
    rig.updates.set_required_version(Some("1.0.5".into()));
    wait_until("scheduled", || rig.updates.status().scheduled_restart.is_some()).await;
    rig.updates.set_required_version(None);
    let status = rig.updates.status();
    assert!(status.scheduled_restart.is_none());
    assert!(serde_json::to_value(&status).unwrap().get("requiredVersion").is_none());
    rig.host.work(&[]);
    tokio::time::sleep(Duration::from_secs(60 * 60)).await;
    assert_eq!((rig.updates.status().phase, rig.fake.state().install_calls), (Phase::Ready, 0));
}

#[tokio::test(start_paused = true)]
async fn a_required_version_without_an_update_server_only_shows() {
    let rig = rig(manual());
    rig.updates.start(false);
    rig.updates.set_required_version(Some("1.0.5".into()));
    settle().await;
    let status = rig.updates.status();
    assert_eq!((status.phase, status.required_version.as_deref()), (Phase::Unsupported, Some("1.0.5")));
    assert_eq!(rig.fake.state().check_calls, 0);
}

/// Answers one request after the other; returns the folder's address and the requested paths.
fn minimum_version_server(answers: Vec<(&'static str, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let folder = format!("http://127.0.0.1:{}/codebot/?key=1", listener.local_addr().unwrap().port());
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let paths = Arc::clone(&asked);
    std::thread::spawn(move || {
        for (status, body) in answers {
            let Ok((mut stream, _)) = listener.accept() else { return };
            let mut request = [0u8; 4096];
            let read = stream.read(&mut request).unwrap_or(0);
            let line = String::from_utf8_lossy(&request[..read]).lines().next().unwrap_or("").to_owned();
            paths.lock().unwrap().push(line.split(' ').nth(1).unwrap_or("").to_owned());
            let length = body.len();
            let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}");
        }
    });
    (folder, asked)
}

#[tokio::test]
async fn the_minimum_version_of_the_update_server_is_followed() {
    use crate::features::{required_update, update_feed::UpdateFeed};
    let rig = rig(manual());
    let (folder, asked) = minimum_version_server(vec![
        ("404 Not Found", "no"),
        ("200 OK", r#"{ "desktop": "1.0.0", "host": "2.0.0" }"#),
        ("200 OK", r#"{ "desktop": "1.0.1" }"#),
        ("503 Service Unavailable", "later"),
        ("200 OK", r#"{ "desktop": "1.2.0" }"#),
        ("200 OK", "<html>not that file</html>"),
        ("200 OK", r#"{ "desktop": "1.0.1" }"#),
    ]);
    let feed = UpdateFeed::load(rig.dir.path().join("feed.json"), Some(folder), None);
    for expected in [None, None, Some("1.0.1"), Some("1.0.1"), Some("1.2.0"), None, Some("1.0.1")] {
        required_update::check(&feed, &rig.updates).await;
        assert_eq!(rig.updates.status().required_version.as_deref(), expected);
    }
    assert_eq!(asked.lock().unwrap().as_slice(), ["/codebot/codebot-minimum-version.json?key=1"; 7]);
    let without_server = UpdateFeed::load(rig.dir.path().join("feed.json"), None, None);
    required_update::check(&without_server, &rig.updates).await;
    assert_eq!(rig.updates.status().required_version, None);
}

#[tokio::test(start_paused = true)]
async fn a_member_request_checks_downloads_and_restarts_now_without_waiting_for_work() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.host.work(&["agent:a"]);
    rig.fake.found(Some("1.1.0"));
    let status = rig.updates.request_from_member("m1".into(), "Ann".into(), RestartMode::Now).unwrap();
    assert_eq!(
        serde_json::to_value(status.scheduled_restart).unwrap(),
        json!({ "requestedBy": "Ann", "mode": "now", "waitingFor": [] })
    );
    // No download preference, no ready update: the request checks, downloads and installs.
    wait_until("installed", || rig.fake.state().install_calls == 1).await;
    assert_eq!(rig.fake.state().download_calls, 1);
    assert_eq!(rig.updates.status().phase, Phase::Installing);
    // A second request while the app restarts is refused.
    assert_eq!(
        rig.updates.request_from_member("m1".into(), "Ann".into(), RestartMode::Now).unwrap_err(),
        text::RESTART_STARTED
    );
}

#[tokio::test(start_paused = true)]
async fn a_member_request_when_idle_waits_and_can_be_refused_or_cancelled() {
    let rig = rig(manual());
    ready(&rig, "1.1.0").await;
    rig.host.work(&["agent:a"]);
    rig.updates.request_from_member("m1".into(), "Ann".into(), RestartMode::WhenIdle).unwrap();
    wait_until("waiting", || {
        rig.updates.status().scheduled_restart.is_some_and(|restart| restart.waiting_for == ["agent:a"])
    })
    .await;
    assert_eq!(rig.fake.state().install_calls, 0);
    assert_eq!(rig.updates.cancel_scheduled_restart().unwrap().scheduled_restart, None);
    rig.host.work(&[]);
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(rig.fake.state().install_calls, 0);
    rig.updates.set_preference(PreferenceChange { allow_remote_updates: Some(false), ..Default::default() }).unwrap();
    assert_eq!(
        rig.updates.request_from_member("m1".into(), "Ann".into(), RestartMode::Now).unwrap_err(),
        text::REMOTE_DISABLED
    );
    assert_eq!(rig.updates.check_for_member().unwrap_err(), text::REMOTE_DISABLED);
}

#[tokio::test(start_paused = true)]
async fn the_preference_is_saved_merged_and_followed() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0"));
    rig.updates.check().await;
    settle().await;
    assert_eq!(rig.fake.state().download_calls, 0);
    let saved = rig
        .updates
        .call("update:set-preference", &[json!({ "autoDownload": true })])
        .await
        .unwrap();
    assert_eq!(saved, json!({ "autoDownload": true, "allowRemoteUpdates": true, "autoInstall": false }));
    // Turning on the download starts the waiting one.
    wait_until("ready", || rig.updates.status().phase == Phase::Ready).await;
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(rig.dir.path().join(PREFERENCE_FILE)).unwrap()).unwrap();
    assert_eq!(stored, json!({ "version": 1, "autoDownload": true, "allowRemoteUpdates": true, "autoInstall": false }));
    assert_eq!(rig.updates.call("update:get-preference", &[]).await.unwrap(), saved);
    // The app's own change is not announced; a server admin's change is.
    assert!(rig.host.preferences.lock().unwrap().is_empty());
    rig.updates.change_settings(PreferenceChange { auto_install: Some(true), ..Default::default() }).unwrap();
    assert_eq!(rig.host.preferences.lock().unwrap().len(), 1);
    rig.updates.set_preference(PreferenceChange { allow_remote_updates: Some(false), ..Default::default() }).unwrap();
    assert_eq!(
        rig.updates.change_settings(PreferenceChange { auto_install: Some(false), ..Default::default() }).unwrap_err(),
        text::REMOTE_DISABLED
    );
}

#[tokio::test(start_paused = true)]
async fn a_new_feed_drops_the_found_update() {
    let rig = rig(manual());
    rig.updates.start(true);
    rig.fake.found(Some("1.1.0"));
    rig.updates.check().await;
    rig.updates.set_feed(false);
    let status = rig.updates.status();
    assert_eq!((status.phase, status.message.as_deref(), status.available_version), (Phase::Unsupported, Some(text::NO_SERVER), None));
    rig.fake.found(None);
    rig.updates.set_feed(true);
    settle().await;
    assert_eq!(rig.updates.status().phase, Phase::UpToDate);
}

#[tokio::test(start_paused = true)]
async fn the_channels_answer() {
    let rig = rig(manual());
    rig.updates.start(true);
    let status = rig.updates.call("update:get-status", &[]).await.unwrap();
    assert_eq!(status["phase"], "idle");
    assert_eq!(rig.updates.call("update:restart-when-idle", &[json!("x")]).await.unwrap_err(), text::TARGET_REQUIRED);
    assert_eq!(rig.updates.call("update:set-preference", &[json!({})]).await.unwrap_err(), text::PREFERENCE_REQUIRED);
    assert_eq!(rig.updates.call("update:cancel-scheduled-restart", &[]).await.unwrap()["phase"], "idle");
    assert_eq!(rig.updates.call("update:cancel-idle-restart", &[]).await.unwrap()["phase"], "idle");
    assert_eq!(rig.updates.call("update:restart-now", &[]).await.unwrap()["phase"], "idle");
    assert_eq!(rig.updates.call("update:install", &[]).await.unwrap_err(), text::NOT_READY);
    for channel in crate::native::UPDATE_CHANNELS {
        assert!(source("packages/contracts/src/ipc-endpoints.ts").contains(&format!("\"{channel}\"")), "{channel}");
    }
}

#[test]
fn the_preference_file_round_trips_and_survives_damage() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("nested").join(PREFERENCE_FILE);
    assert_eq!(read_preference(&file), Preference::default());
    let changed = Preference { auto_download: false, allow_remote_updates: true, auto_install: true };
    write_preference(&file, &changed).unwrap();
    assert_eq!(read_preference(&file), changed);
    std::fs::write(&file, r#"{ "version": 1, "autoDownload": false, "autoInstall": "yes" }"#).unwrap();
    assert_eq!(read_preference(&file), Preference { auto_download: false, ..Preference::default() });
    std::fs::write(&file, r#"{ "version": 2, "autoDownload": false }"#).unwrap();
    assert_eq!(read_preference(&file), Preference::default());
    std::fs::write(&file, "{ not json").unwrap();
    assert_eq!(read_preference(&file), Preference::default());
    let store = source("src/main/update-preference-store.ts");
    assert!(store.contains(
        "const DEFAULT_PREFERENCE: UpdatePreference = { autoDownload: true, allowRemoteUpdates: true, autoInstall: false };"
    ));
    assert!(store.contains(&format!("export const UPDATE_PREFERENCE_FILE = \"{PREFERENCE_FILE}\";")));
}

#[test]
fn the_updater_is_on_in_a_packaged_app_with_a_key() {
    assert!(updater_switch(None, true, true));
    assert!(!updater_switch(None, true, false));
    assert!(!updater_switch(None, false, true));
    assert!(updater_switch(Some(" On "), false, false));
    assert!(!updater_switch(Some("0"), true, true));
    assert!(updater_switch(Some("maybe"), true, true));
}

#[test]
fn a_nix_store_install_is_updated_by_nix() {
    assert_eq!(unsupported_message(Path::new("/nix/store/abc-codebot/bin/codebot")), text::MANAGED_BY_NIX);
    assert_eq!(unsupported_message(Path::new("/Applications/OpenBot Code.app")), text::UNSUPPORTED);
}

#[test]
fn iso_time_matches_javascript() {
    assert_eq!(iso_from_unix_millis(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso_from_unix_millis(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
    assert_eq!(iso_from_unix_millis(951_782_400_000), "2000-02-29T00:00:00.000Z");
    assert_eq!(iso_from_unix_millis(4_102_444_799_999), "2099-12-31T23:59:59.999Z");
}

/// The real backend (`tauri-plugin-updater`) against a local mock feed: a test key, a manifest and an artifact on
/// 127.0.0.1. Nothing is installed.
#[cfg(feature = "updater")]
mod mock_feed {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::update::tauri_backend::TauriBackend;

    /// A minisign test key (seed of sevens, `shell-feat-sign` in the status doc) and the signatures of
    /// `codebot-mock-update` and of other bytes. Not a release key.
    const PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IGNvZGVib3QgdGVzdCBrZXkKUldRQkFnTUVCUVlIQ09wS2JHUGluRklLdnZWUWV4TXV4Zm1WUjNhdXZyNTdra0llNm1rVVJ0SXMK";
    const GOOD: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQpSV1FCQWdNRUJRWUhDSTJRbGxsaU55V001Yll5amNlL0NaQy9DLzRQb0JuVFZpRWF3RUtldWlGbVVHN1AwOTdpY2lNaVJIMXdJU05GWEt2cmdzVHpWVTRmZVhsRjBJeU9Cd1E9CnRydXN0ZWQgY29tbWVudDogdGltZXN0YW1wOjAJZmlsZTphcHAudGFyLmd6Ck9NZ29LYkV5VTlCSzUyaDlEbXFTV01qOUdOdGV2MGtYc2ljalhMRkRKYm1FWjl3V2orc0VJZ2NzYTJNa2FLaDVCVHZjTkJqUmZ4T1QxOHZ0MHFHNUJnPT0K";
    const OTHER: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZQpSV1FCQWdNRUJRWUhDQ2hUb0tVQ1ZwRHhYT1NIOG9tNDNjMW81SUwveFg0bmw2OE9FR2daUnE3djY2YWV6VXRLU1kzSTA5UUtzYjg5cjFVUVRmNXh1c2hTMjFkZENmQmNtQUU9CnRydXN0ZWQgY29tbWVudDogdGltZXN0YW1wOjAJZmlsZTphcHAudGFyLmd6ClBLaHB4QVFCQTlyeEtGMUVrbFJ4UWljdDJieU5ialZlV3BDQ0d5MGlhSjZ5aDZsRVg0RXRsUUl2T3JrblBodVFsU2pJWURVeFpBRkhaMnhxRmd6aERnPT0K";
    const ARTIFACT: &[u8] = b"codebot-mock-update";

    /// The manifest that release.yml published for v0.80.55 (the signature is the base64 of the whole `.sig` file).
    const RELEASE_MANIFEST: &str = r#"{
  "version": "0.80.55",
  "notes": "CodeBot v0.80.55",
  "pub_date": "2026-12-11T11:01:16.142Z",
  "platforms": {
    "darwin-aarch64": {
      "signature": "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUc01PV3VNUUo3cWhCRitwZmx5NDZXUWRvRlArY1QrWU1CQXdJZ3AxRkR3VTNueVh0WlJabWRCUEZxcHpJV2RmelVZR1V1RHpXL25tOTJkczJwQ3pYZDhZMVUxdGcyWHd3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk2OTg2ODc0CWZpbGU6T3BlbkJvdCBDb2RlLmFwcC50YXIuZ3oJdmVyc2lvbjowLjgwLjU1CjJ3MDdxRWFVS0R6V3Y1ZEFVUlVRQjFlU0lvU0J1N0hKVDNhWW50VWVuSFRZWUxLWmVLdTVYQStLays4TXZLTVpUV1dSNmVEK1dpbDltTEFXWG9mZ0RnPT0K",
      "url": "https://github.com/ibrahimbisen/CodeBot/releases/download/v0.80.55/OpenBot-Code-0.80.55-arm64.app.tar.gz"
    }
  }
}"#;

    /// The plugin looks up `{os}-{arch}` (`darwin-aarch64` on Apple Silicon); the signature is a minisign file whose
    /// trusted comment names the release version, which the plugin compares with the announced one.
    #[test]
    fn the_release_manifest_has_the_key_and_the_signature_the_plugin_reads() {
        use base64::Engine;
        let manifest: Value = serde_json::from_str(RELEASE_MANIFEST).unwrap();
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        assert_eq!(tauri_plugin_updater::target().as_deref(), Some("darwin-aarch64"));
        let platform = &manifest["platforms"]["darwin-aarch64"];
        let sig = base64::engine::general_purpose::STANDARD.decode(platform["signature"].as_str().unwrap()).unwrap();
        let sig = String::from_utf8(sig).unwrap();
        let comment = sig.lines().find(|line| line.starts_with("trusted comment: ")).unwrap();
        assert!(comment.split('\t').any(|field| field == "version:0.80.55"), "{comment}");
        assert!(platform["url"].as_str().unwrap().ends_with(".app.tar.gz"));
    }

    /// Serves `/tauri-latest.json` (when `manifest`) and `/app.tar.gz` on a free local port; returns the feed URL.
    fn serve(signature: &'static str, manifest: bool) -> url::Url {
        serve_feed(signature, manifest, true)
    }

    fn serve_feed(signature: &'static str, manifest: bool, has_this_system: bool) -> url::Url {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = [0u8; 4096];
                let read = stream.read(&mut request).unwrap_or(0);
                let line = String::from_utf8_lossy(&request[..read]).lines().next().unwrap_or("").to_owned();
                let (status, body): (&str, Vec<u8>) = if line.starts_with("GET /tauri-latest.json") && manifest {
                    let target = if has_this_system {
                        tauri_plugin_updater::target().unwrap()
                    } else {
                        "another-system".to_owned()
                    };
                    let body = json!({
                        "version": "9.9.9",
                        "notes": "mock",
                        "pub_date": "2026-12-10T00:00:00Z",
                        "platforms": { target: { "signature": signature, "url": format!("http://127.0.0.1:{port}/app.tar.gz") } },
                    });
                    ("200 OK", body.to_string().into_bytes())
                } else if line.starts_with("GET /app.tar.gz") {
                    ("200 OK", ARTIFACT.to_vec())
                } else {
                    ("404 Not Found", b"missing".to_vec())
                };
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        url::Url::parse(&format!("http://127.0.0.1:{port}/tauri-latest.json")).unwrap()
    }

    fn backend(app: &tauri::App<tauri::test::MockRuntime>, feed: url::Url) -> TauriBackend<tauri::test::MockRuntime> {
        TauriBackend::new(
            app.handle().clone(),
            PUBKEY.to_owned(),
            Box::new(move || Some(feed.clone())),
            Box::new(|_, _| panic!("the test never installs")),
        )
    }

    fn mock_app() -> tauri::App<tauri::test::MockRuntime> {
        // The app's `plugins.updater` (tauri.conf.json) with the test key.
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().plugins.0.insert("updater".into(), json!({ "pubkey": PUBKEY, "endpoints": [] }));
        tauri::test::mock_builder()
            .plugin(tauri_plugin_updater::Builder::new().pubkey(PUBKEY).build())
            .build(context)
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_signed_update_is_found_and_downloaded() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let host = Arc::new(FakeHost::default());
        let updates = Updates::new(Some(backend(&app, serve(GOOD, true))), host.clone(), manual(), options(dir.path()));
        updates.start(true);
        let status = updates.check().await;
        assert_eq!((status.phase, status.available_version.as_deref()), (Phase::Available, Some("9.9.9")), "{status:?}");
        let status = updates.download().await;
        assert_eq!((status.phase, status.progress), (Phase::Ready, Some(100)), "{status:?}");
        assert!(host.statuses.lock().unwrap().iter().any(|status| status.phase == Phase::Downloading && status.progress == Some(100)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_later_check_without_an_update_keeps_the_download() {
        let app = mock_app();
        let feed = Arc::new(Mutex::new(serve(GOOD, true)));
        let current = Arc::clone(&feed);
        let backend = TauriBackend::new(
            app.handle().clone(),
            PUBKEY.to_owned(),
            Box::new(move || Some(current.lock().unwrap().clone())),
            Box::new(|_, _| panic!("the test never installs")),
        );
        assert_eq!(backend.check().await.unwrap().as_deref(), Some("9.9.9"));
        backend.download(&|_| {}).await.unwrap();
        *feed.lock().unwrap() = serve_feed(GOOD, true, false);
        assert_eq!(backend.check().await.unwrap(), None);
        assert_eq!(backend.downloaded_version().await.as_deref(), Some("9.9.9"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_wrong_signature_is_refused() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let updates =
            Updates::new(Some(backend(&app, serve(OTHER, true))), Arc::new(FakeHost::default()), manual(), options(dir.path()));
        updates.start(true);
        assert_eq!(updates.check().await.phase, Phase::Available);
        let status = updates.download().await;
        assert_eq!(status.error_code, Some(FailureCode::DownloadFailed));
        assert_eq!(status.message.as_deref(), Some(text::SIGNATURE_NOT_CONFIRMED));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_feed_without_a_manifest_has_no_release() {
        let app = mock_app();
        let dir = tempfile::tempdir().unwrap();
        let updates =
            Updates::new(Some(backend(&app, serve(GOOD, false))), Arc::new(FakeHost::default()), manual(), options(dir.path()));
        updates.start(true);
        let status = updates.check().await;
        assert_eq!((status.phase, status.message.as_deref()), (Phase::Error, Some(text::CHECK_NO_RELEASE)), "{status:?}");
    }
}
