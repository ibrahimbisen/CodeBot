//! The run marker: port of `src/main/run-marker.ts` (`RunMarker`, `countCrashDumps`) and its wiring in
//! `src/main/index.ts`.
//!
//! The file `<data>/codebot-run-marker-v1.json` tells the next start how this run ended. The start writes `running`;
//! a heartbeat writes the time every 60 s; the sleep and wake, the operating system's shut down, the quit (with its
//! reason), the quit that took too long and the clean end change it. The next start reads it: a run that did not end
//! `clean` (and did not end for an update, a session end or a shut down of the operating system) gives the warning
//! "The previous run did not quit cleanly (phase, uptime class, N crash dumps)."
//!
//! Each write goes to `<file>.tmp` (mode 0600), then takes the place of the file. The writes are synchronous, under one
//! lock, so the file always has the latest record (the TypeScript class writes the heartbeat and the wake later, on a
//! `.pending` file, only to keep Node's event loop free).
//!
//! Crash dumps: Electron counts the `.dmp` files of `app.getPath("crashDumps")` (`<data>/Crashpad`) that were made
//! between the last heartbeat and this start. The Tauri shell counts the same folder; `crash_note` writes a `.dmp`
//! note there when the shell ends on a fatal signal or exception.
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const RUN_MARKER_FILE: &str = "codebot-run-marker-v1.json";
/// `app.getPath("crashDumps")` of Electron: `<userData>/Crashpad`.
pub const CRASH_DUMPS_FOLDER: &str = "Crashpad";
const RUN_HEARTBEAT: Duration = Duration::from_secs(60);
const MAX_CRASH_DUMPS: usize = 10;
const CRASH_DUMP_DEPTH: usize = 3;
const UPTIME_CLASSES: [(&str, f64); 5] = [
    ("lt1m", 60_000.0),
    ("lt10m", 10.0 * 60_000.0),
    ("lt1h", 60.0 * 60_000.0),
    ("lt8h", 8.0 * 60.0 * 60_000.0),
    ("lt24h", 24.0 * 60.0 * 60_000.0),
];
const CLEAN_QUIT_REASONS: [&str; 2] = ["update", "session_end"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Quitting,
    QuitTimeout,
    Clean,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            State::Running => "running",
            State::Quitting => "quitting",
            State::QuitTimeout => "quit_timeout",
            State::Clean => "clean",
        }
    }
}

/// `RunMarkerRecord`. Unknown keys are ignored, as Effect's schema does; every key of the schema must be there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub version: u8,
    pub app_version: String,
    #[serde(serialize_with = "time_number")]
    pub started_at: f64,
    #[serde(serialize_with = "time_number")]
    pub heartbeat_at: f64,
    pub state: State,
    #[serde(deserialize_with = "present")]
    pub quit_reason: Option<String>,
    pub sleeping: bool,
    pub slept: bool,
    pub os_shutdown: bool,
}

/// A key that `Schema.NullOr` needs: present, `null` or a value.
pub(super) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(input: D) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(input)
}

/// A time in milliseconds as `JSON.stringify` writes it: whole numbers without a fraction.
pub(super) fn time_number<S: Serializer>(value: &f64, output: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        #[allow(clippy::cast_possible_truncation)]
        output.serialize_i64(*value as i64)
    } else {
        output.serialize_f64(*value)
    }
}

/// `decodeRunMarker` of the file text: None for a missing, unreadable or invalid file.
pub fn decode(text: &str) -> Option<Record> {
    let record: Record = serde_json::from_str(text).ok()?;
    (record.version == 1 && record.started_at.is_finite() && record.heartbeat_at.is_finite()).then_some(record)
}

/// `UncleanExitProperties`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UncleanExit {
    pub phase: &'static str,
    pub previous_app_version: String,
    pub uptime_class: &'static str,
    pub crash_dump_count: usize,
    pub slept: bool,
    pub ended_asleep: bool,
    pub os_restarted: bool,
    pub host_kind: &'static str,
}

impl UncleanExit {
    /// The warning of `index.ts`.
    pub fn warning(&self) -> String {
        format!(
            "The previous run did not quit cleanly ({}, {}, {} crash dumps).",
            self.phase, self.uptime_class, self.crash_dump_count
        )
    }
}

/// `RunMarkerOptions`. The Tauri shell has no server mode, so the host is always `desktop`.
#[derive(Clone, Debug)]
pub struct Options {
    pub user_data: PathBuf,
    pub crash_dumps: PathBuf,
    pub app_version: String,
    pub server: bool,
    pub now: f64,
    pub booted_at: f64,
}

/// `uncleanExit`.
pub fn unclean_exit(record: &Record, options: &Options) -> Option<UncleanExit> {
    if record.state == State::Clean || record.os_shutdown {
        return None;
    }
    if record.state == State::Quitting && record.quit_reason.as_deref().is_some_and(|reason| CLEAN_QUIT_REASONS.contains(&reason)) {
        return None;
    }
    let uptime = (record.heartbeat_at - record.started_at).max(0.0);
    Some(UncleanExit {
        phase: record.state.name(),
        previous_app_version: record.app_version.clone(),
        uptime_class: UPTIME_CLASSES.iter().find(|(_, limit)| uptime < *limit).map_or("ge24h", |(name, _)| name),
        crash_dump_count: MAX_CRASH_DUMPS.min(count_crash_dumps(&options.crash_dumps, record.heartbeat_at, options.now)),
        slept: record.slept,
        ended_asleep: record.sleeping,
        os_restarted: options.booted_at > record.heartbeat_at,
        host_kind: if options.server { "server" } else { "desktop" },
    })
}

/// `countCrashDumps`: the `.dmp` files made in `[from, to)` (milliseconds), in the folder and its folders, three levels
/// deep. Links are not followed.
pub fn count_crash_dumps(directory: &Path, from: f64, to: f64) -> usize {
    count_dumps_at(directory, from, to, 0)
}

fn count_dumps_at(directory: &Path, from: f64, to: f64, depth: usize) -> usize {
    if depth >= CRASH_DUMP_DEPTH {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(directory) else { return 0 };
    let mut count = 0;
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else { continue };
        let path = entry.path();
        if kind.is_dir() {
            count += count_dumps_at(&path, from, to, depth + 1);
        } else if kind.is_file() && entry.file_name().to_string_lossy().ends_with(".dmp") {
            let modified = std::fs::metadata(&path).and_then(|meta| meta.modified()).map_or(f64::NAN, millis_of);
            if modified >= from && modified < to {
                count += 1;
            }
        }
    }
    count
}

fn millis_of(time: SystemTime) -> f64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => after.as_secs_f64() * 1000.0,
        Err(before) => -(before.duration().as_secs_f64() * 1000.0),
    }
}

/// `Date.now()`.
pub fn now_millis() -> f64 {
    #[allow(clippy::cast_precision_loss)]
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |after| after.as_millis() as f64)
}

/// `Date.now() - os.uptime() * 1000`: when the computer started, with the time asleep (as Node's `os.uptime`).
pub fn booted_at_millis() -> f64 {
    let now = now_millis();
    system_uptime().map_or(now, |uptime| now - uptime.as_secs_f64().floor() * 1000.0)
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn system_uptime() -> Option<Duration> {
    let mut boot = libc::timeval { tv_sec: 0, tv_usec: 0 };
    let mut size = std::mem::size_of::<libc::timeval>();
    let name = c"kern.boottime";
    // SAFETY: the name is a C string; `boot` and `size` are valid for the write of one `timeval`.
    let result = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut boot).cast(), &raw mut size, std::ptr::null_mut(), 0) };
    if result != 0 {
        return None;
    }
    let booted = UNIX_EPOCH + Duration::from_secs(u64::try_from(boot.tv_sec).ok()?);
    SystemTime::now().duration_since(booted).ok()
}

#[cfg(target_os = "linux")]
fn system_uptime() -> Option<Duration> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    Duration::try_from_secs_f64(text.split_whitespace().next()?.parse().ok()?).ok()
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn system_uptime() -> Option<Duration> {
    // SAFETY: no arguments.
    Some(Duration::from_millis(unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn system_uptime() -> Option<Duration> {
    None
}

struct Inner {
    record: Record,
    heartbeat: Option<Sender<()>>,
    every: Duration,
}

/// `RunMarker`: the marker of this run.
pub struct RunMarker {
    path: PathBuf,
    inner: Mutex<Inner>,
}

impl RunMarker {
    /// `RunMarker.start`: reads the marker of the previous run, writes `running` and starts the heartbeat.
    pub fn start(options: &Options) -> (Arc<RunMarker>, Option<UncleanExit>) {
        Self::start_with(options, RUN_HEARTBEAT)
    }

    fn start_with(options: &Options, every: Duration) -> (Arc<RunMarker>, Option<UncleanExit>) {
        let path = options.user_data.join(RUN_MARKER_FILE);
        let previous = std::fs::read_to_string(&path).ok().and_then(|text| decode(&text)).and_then(|record| unclean_exit(&record, options));
        let record = Record {
            version: 1,
            app_version: options.app_version.clone(),
            started_at: options.now,
            heartbeat_at: options.now,
            state: State::Running,
            quit_reason: None,
            sleeping: false,
            slept: false,
            os_shutdown: false,
        };
        let marker = Arc::new(RunMarker { path, inner: Mutex::new(Inner { record, heartbeat: None, every }) });
        {
            let inner = marker.inner.lock().unwrap_or_else(|e| e.into_inner());
            marker.write(&inner.record);
        }
        marker.start_heartbeat(&mut marker.inner.lock().unwrap_or_else(|e| e.into_inner()));
        (marker, previous)
    }

    fn start_heartbeat(self: &Arc<Self>, inner: &mut Inner) {
        let every = inner.every;
        let (stop, stopped) = mpsc::channel::<()>();
        let beat = Arc::downgrade(self);
        let started = std::thread::Builder::new().name("codebot-run-marker".into()).spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(every) {
                let Some(marker) = beat.upgrade() else { return };
                marker.update(|_| {});
            }
        });
        if started.is_ok() {
            inner.heartbeat = Some(stop);
        }
    }

    pub fn keeps_running_after(self: &Arc<Self>, reason: &str) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.record.state != State::Quitting || inner.record.quit_reason.as_deref() != Some(reason) {
            return false;
        }
        self.change(&mut inner, |record| {
            record.state = State::Running;
            record.quit_reason = None;
        });
        self.start_heartbeat(&mut inner);
        true
    }

    pub fn suspend(&self) {
        self.update(|record| {
            record.sleeping = true;
            record.slept = true;
        });
    }

    pub fn resume(&self) {
        self.update(|record| record.sleeping = false);
    }

    pub fn os_shutdown(&self) {
        self.update(|record| record.os_shutdown = true);
    }

    pub fn quitting(&self, reason: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.record.state != State::Running {
            return;
        }
        inner.heartbeat = None;
        self.change(&mut inner, |record| {
            record.state = State::Quitting;
            record.quit_reason = Some(reason.to_owned());
        });
    }

    pub fn quit_timed_out(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.record.state == State::Clean {
            return;
        }
        inner.heartbeat = None;
        self.change(&mut inner, |record| record.state = State::QuitTimeout);
    }

    pub fn clean(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.heartbeat = None;
        self.change(&mut inner, |record| record.state = State::Clean);
    }

    #[cfg(test)]
    fn record(&self) -> Record {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).record.clone()
    }

    fn update(&self, change: impl FnOnce(&mut Record)) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.change(&mut inner, change);
    }

    /// `#change` then the write: nothing changes after `clean`; each change sets the heartbeat time.
    fn change(&self, inner: &mut Inner, change: impl FnOnce(&mut Record)) {
        if inner.record.state == State::Clean {
            return;
        }
        change(&mut inner.record);
        inner.record.heartbeat_at = now_millis();
        self.write(&inner.record);
    }

    /// `#writeNow`: `<file>.tmp` with mode 0600, then the rename. A failed write is ignored.
    fn write(&self, record: &Record) {
        let Ok(mut content) = serde_json::to_string(record) else { return };
        content.push('\n');
        let _ = write_replacing(&self.path, content.as_bytes());
    }
}

/// Writes `<path>.tmp` (mode 0600 on Unix), then renames it to `path`.
pub(super) fn write_replacing(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temporary)?;
    file.write_all(content)?;
    drop(file);
    std::fs::rename(&temporary, path)
}

/// The marker of this run (set at the start of the app that holds the data folder).
static RUN: Mutex<Option<Arc<RunMarker>>> = Mutex::new(None);

fn current() -> Option<Arc<RunMarker>> {
    RUN.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The start of the app (`index.ts`, after `startMainLog`): the marker of this run, and the warning about the previous
/// one.
pub fn start(user_data: &Path, app_version: &str) -> Option<u64> {
    let options = Options {
        user_data: user_data.to_path_buf(),
        crash_dumps: user_data.join(CRASH_DUMPS_FOLDER),
        app_version: app_version.to_owned(),
        server: false,
        now: now_millis(),
        booted_at: booted_at_millis(),
    };
    let unclean = still_running(&options);
    let (marker, previous) = RunMarker::start(&options);
    *RUN.lock().unwrap_or_else(|e| e.into_inner()) = Some(marker);
    if let Some(previous) = previous {
        tracing::warn!("{}", previous.warning());
    }
    unclean
}

fn still_running(options: &Options) -> Option<u64> {
    let text = std::fs::read_to_string(options.user_data.join(RUN_MARKER_FILE)).ok()?;
    let record = decode(&text).filter(|record| record.state == State::Running && unclean_exit(record, options).is_some())?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(record.heartbeat_at.max(0.0) as u64)
}

/// `powerMonitor.on("suspend")`.
pub fn suspend() {
    if let Some(marker) = current() {
        marker.suspend();
    }
}

/// `powerMonitor.on("resume")`.
pub fn resume() {
    if let Some(marker) = current() {
        marker.resume();
    }
}

/// `powerMonitor.on("shutdown")`.
pub fn os_shutdown() {
    if let Some(marker) = current() {
        marker.os_shutdown();
    }
}

/// `recordExit(reason)`.
pub fn quitting(reason: &str) {
    if let Some(marker) = current() {
        marker.quitting(reason);
    }
}

pub fn keeps_running_after(reason: &str) -> bool {
    current().is_some_and(|marker| marker.keeps_running_after(reason))
}

/// `forceExitAfterShutdownDeadline`.
pub fn quit_timed_out() {
    if let Some(marker) = current() {
        marker.quit_timed_out();
    }
}

/// The end of `prepareForShutdown`.
pub fn clean() {
    if let Some(marker) = current() {
        marker.clean();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(dir: &Path, now: f64, booted_at: f64) -> Options {
        Options {
            user_data: dir.to_path_buf(),
            crash_dumps: dir.join(CRASH_DUMPS_FOLDER),
            app_version: "1.2.3".into(),
            server: false,
            now,
            booted_at,
        }
    }

    fn write_record(dir: &Path, record: &serde_json::Value) {
        std::fs::write(dir.join(RUN_MARKER_FILE), format!("{record}\n")).unwrap();
    }

    fn read_record(dir: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join(RUN_MARKER_FILE)).unwrap()).unwrap()
    }

    fn previous(state: &str, reason: Option<&str>, heartbeat_at: f64) -> serde_json::Value {
        serde_json::json!({
            "version": 1, "appVersion": "1.2.2", "startedAt": 1_000, "heartbeatAt": heartbeat_at, "state": state,
            "quitReason": reason, "sleeping": true, "slept": true, "osShutdown": false
        })
    }

    #[test]
    fn the_file_has_the_electron_shape_and_the_states_follow_the_quit() {
        let dir = tempfile::tempdir().unwrap();
        let (marker, previous) = RunMarker::start_with(&options(dir.path(), 5_000.0, 0.0), Duration::from_secs(3600));
        assert_eq!(previous, None);
        let text = std::fs::read_to_string(dir.path().join(RUN_MARKER_FILE)).unwrap();
        assert_eq!(
            text,
            "{\"version\":1,\"appVersion\":\"1.2.3\",\"startedAt\":5000,\"heartbeatAt\":5000,\"state\":\"running\",\"quitReason\":null,\"sleeping\":false,\"slept\":false,\"osShutdown\":false}\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir.path().join(RUN_MARKER_FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        marker.suspend();
        assert_eq!(read_record(dir.path())["sleeping"], true);
        assert_eq!(read_record(dir.path())["slept"], true);
        marker.resume();
        assert_eq!(read_record(dir.path())["sleeping"], false);
        assert_eq!(read_record(dir.path())["slept"], true);
        marker.quitting("menu");
        assert_eq!(read_record(dir.path())["state"], "quitting");
        assert_eq!(read_record(dir.path())["quitReason"], "menu");
        // Only the first reason counts.
        marker.quitting("update");
        assert_eq!(read_record(dir.path())["quitReason"], "menu");
        marker.quit_timed_out();
        assert_eq!(read_record(dir.path())["state"], "quit_timeout");
        marker.clean();
        assert_eq!(read_record(dir.path())["state"], "clean");
        // Nothing changes after the clean end.
        marker.quit_timed_out();
        marker.os_shutdown();
        assert_eq!(read_record(dir.path())["state"], "clean");
        assert_eq!(read_record(dir.path())["osShutdown"], false);
        assert!(!dir.path().join(format!("{RUN_MARKER_FILE}.tmp")).exists());
        assert!(read_record(dir.path())["heartbeatAt"].as_f64().unwrap() > 5_000.0);
    }

    #[test]
    fn the_heartbeat_writes_the_time_until_the_quit() {
        let dir = tempfile::tempdir().unwrap();
        let (marker, _) = RunMarker::start_with(&options(dir.path(), 5_000.0, 0.0), Duration::from_millis(20));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while read_record(dir.path())["heartbeatAt"] == 5_000 {
            assert!(std::time::Instant::now() < deadline, "no heartbeat");
            std::thread::sleep(Duration::from_millis(10));
        }
        marker.quitting("quit");
        let after_quit = marker.record().heartbeat_at;
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(marker.record().heartbeat_at, after_quit);
    }

    #[test]
    fn a_failed_install_puts_the_marker_back_and_the_heartbeat_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let (marker, _) = RunMarker::start_with(&options(dir.path(), 5_000.0, 0.0), Duration::from_millis(20));
        assert!(!marker.keeps_running_after("update"));
        marker.quitting("update");
        assert_eq!(read_record(dir.path())["state"], "quitting");
        assert!(marker.keeps_running_after("update"));
        assert_eq!(read_record(dir.path())["state"], "running");
        assert_eq!(read_record(dir.path())["quitReason"], serde_json::Value::Null);
        let resumed = marker.record().heartbeat_at;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while marker.record().heartbeat_at <= resumed {
            assert!(std::time::Instant::now() < deadline, "no heartbeat");
            std::thread::sleep(Duration::from_millis(10));
        }
        marker.quitting("menu");
        assert!(!marker.keeps_running_after("update"));
        assert_eq!(read_record(dir.path())["state"], "quitting");
        assert_eq!(read_record(dir.path())["quitReason"], "menu");
    }

    #[test]
    fn the_previous_run_gives_the_electron_warning() {
        let dir = tempfile::tempdir().unwrap();
        let start = |now: f64, booted_at: f64| RunMarker::start_with(&options(dir.path(), now, booted_at), Duration::from_secs(3600)).1;
        // A run that ended in the middle, 30 s after its start, asleep, before the computer started again.
        write_record(dir.path(), &previous("running", None, 31_000.0));
        let unclean = start(100_000.0, 50_000.0).unwrap();
        assert_eq!(
            unclean,
            UncleanExit {
                phase: "running",
                previous_app_version: "1.2.2".into(),
                uptime_class: "lt1m",
                crash_dump_count: 0,
                slept: true,
                ended_asleep: true,
                os_restarted: true,
                host_kind: "desktop",
            }
        );
        assert_eq!(unclean.warning(), "The previous run did not quit cleanly (running, lt1m, 0 crash dumps).");
        // The classes of the uptime.
        for (heartbeat, class) in [(1_000.0 + 59_999.0, "lt1m"), (1_000.0 + 60_000.0, "lt10m"), (1_000.0 + 3_600_000.0, "lt8h"), (1_000.0 + 86_400_000.0, "ge24h")] {
            write_record(dir.path(), &previous("quit_timeout", Some("menu"), heartbeat));
            let unclean = start(1e9, 0.0).unwrap();
            assert_eq!((unclean.phase, unclean.uptime_class, unclean.os_restarted), ("quit_timeout", class, false));
        }
        // A quit for an update or a session end, a shut down of the system and a clean end give no warning.
        for (state, reason) in [("quitting", Some("update")), ("quitting", Some("session_end")), ("clean", None)] {
            write_record(dir.path(), &previous(state, reason, 2_000.0));
            assert_eq!(start(1e9, 0.0), None, "{state} {reason:?}");
        }
        let mut shut_down = previous("running", None, 2_000.0);
        shut_down["osShutdown"] = true.into();
        write_record(dir.path(), &shut_down);
        assert_eq!(start(1e9, 0.0), None);
        // A quit for another reason does.
        write_record(dir.path(), &previous("quitting", Some("menu"), 2_000.0));
        assert_eq!(start(1e9, 0.0).unwrap().phase, "quitting");
        // An invalid file is no previous run.
        for text in ["{", "{\"version\":2}", "null"] {
            std::fs::write(dir.path().join(RUN_MARKER_FILE), text).unwrap();
            assert_eq!(start(1e9, 0.0), None, "{text}");
        }
        let mut missing_key = previous("running", None, 2_000.0);
        missing_key.as_object_mut().unwrap().remove("quitReason");
        write_record(dir.path(), &missing_key);
        assert_eq!(start(1e9, 0.0), None);
        let mut extra_key = previous("running", None, 2_000.0);
        extra_key["more"] = 1.into();
        write_record(dir.path(), &extra_key);
        assert!(start(1e9, 0.0).is_some());
    }

    #[test]
    fn crash_dumps_are_counted_in_the_time_and_three_levels_deep() {
        let dir = tempfile::tempdir().unwrap();
        let dumps = dir.path().join(CRASH_DUMPS_FOLDER);
        let deep = dumps.join("a").join("b");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::create_dir_all(dumps.join("a").join("b").join("c")).unwrap();
        for path in [dumps.join("one.dmp"), dumps.join("a").join("two.dmp"), deep.join("three.dmp"), deep.join("c").join("too-deep.dmp"), dumps.join("log.txt")] {
            std::fs::write(path, b"x").unwrap();
        }
        let now = now_millis();
        assert_eq!(count_crash_dumps(&dumps, now - 60_000.0, now + 60_000.0), 3);
        assert_eq!(count_crash_dumps(&dumps, now + 60_000.0, now + 120_000.0), 0);
        assert_eq!(count_crash_dumps(&dir.path().join("none"), 0.0, f64::MAX), 0);
        for index in 0..12 {
            std::fs::write(dumps.join(format!("more-{index}.dmp")), b"x").unwrap();
        }
        write_record(dir.path(), &previous("running", None, now - 60_000.0));
        let unclean = RunMarker::start_with(&options(dir.path(), now + 60_000.0, 0.0), Duration::from_secs(3600)).1.unwrap();
        assert_eq!(unclean.crash_dump_count, MAX_CRASH_DUMPS);
    }

    #[test]
    fn the_computer_start_time_is_before_now() {
        let booted = booted_at_millis();
        let now = now_millis();
        assert!(booted <= now);
        assert!(system_uptime().is_some());
    }

    #[test]
    fn the_constants_are_those_of_typescript() {
        let source = std::fs::read_to_string(format!("{}/../../src/main/run-marker.ts", env!("CARGO_MANIFEST_DIR"))).unwrap();
        for line in [
            "export const RUN_MARKER_FILE = \"codebot-run-marker-v1.json\";",
            "const RUN_HEARTBEAT_MS = 60_000;",
            "const MAX_CRASH_DUMPS = 10;",
            "const CRASH_DUMP_DEPTH = 3;",
            "const CLEAN_QUIT_REASONS: ReadonlySet<string> = new Set([\"update\", \"session_end\"]);",
            "[\"lt8h\", 8 * 60 * 60_000],",
        ] {
            assert!(source.contains(line), "{line}");
        }
        let index = std::fs::read_to_string(format!("{}/../../src/main/index.ts", env!("CARGO_MANIFEST_DIR"))).unwrap();
        assert!(index.contains("`The previous run did not quit cleanly (${previousUncleanExit.phase}, ${previousUncleanExit.uptime_class}, ${previousUncleanExit.crash_dump_count} crash dumps).`"));
    }
}
