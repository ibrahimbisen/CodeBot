//! The start attempts: port of `src/main/start-attempts.ts` (`StartAttempts`), `start-recovery-release.ts`
//! (`readDatabaseSchemaVersion`, `compatiblePreviousRelease`), `released-schema-versions.ts`, the `isNewerRelease` of
//! `@codebot/contracts/release-version` and their wiring in `src/main/index.ts`.
//!
//! The file `<data>/codebot-start-attempts-v1.json` counts the starts of this version that did not finish in a row.
//! A start writes `starting`; the main page's first load finishes it (`finished`: the count goes to 0, the version is
//! the last good one). A failed start (`failed`: an error of the start, or a panic: Electron's `uncaughtException`),
//! a crash during the start (a crash dump, see `run_marker`) and a start that a quit ended are told apart by the next
//! start. At 3 failures in a row the start shows the recovery window (`start_recovery`).
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::run_marker::{count_crash_dumps, present, time_number, write_replacing};

pub const START_ATTEMPTS_FILE: &str = "codebot-start-attempts-v1.json";
const START_FAILURE_LIMIT: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    Error,
    Exception,
    Crash,
}

impl Failure {
    pub fn name(self) -> &'static str {
        match self {
            Failure::Error => "error",
            Failure::Exception => "exception",
            Failure::Crash => "crash",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptState {
    Starting,
    Failed,
    Quitting,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attempt {
    #[serde(serialize_with = "time_number")]
    pub started_at: f64,
    pub state: AttemptState,
    #[serde(deserialize_with = "present")]
    pub failure: Option<Failure>,
    pub os_shutdown: bool,
}

/// `StartAttemptsRecord`. `lastGoodSchemaVersion` and `loopVersion` may be missing (`optionalKey`); this port always
/// writes them, as the TypeScript class does.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    pub version: u8,
    pub app_version: String,
    pub consecutive_failures: u64,
    #[serde(deserialize_with = "present")]
    pub last_failure: Option<Failure>,
    #[serde(deserialize_with = "present")]
    pub last_good_version: Option<String>,
    #[serde(default)]
    pub last_good_schema_version: Option<i64>,
    #[serde(default)]
    pub loop_version: Option<String>,
    #[serde(deserialize_with = "present")]
    pub attempt: Option<Attempt>,
}

/// `decodeStartAttempts` of the file text.
pub fn decode(text: &str) -> Option<Record> {
    let record: Record = serde_json::from_str(text).ok()?;
    (record.version == 1 && record.attempt.as_ref().is_none_or(|attempt| attempt.started_at.is_finite())).then_some(record)
}

/// `PreviousStartOutcome`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    None,
    Finished,
    Failed,
    Crashed,
    Quit,
    OsRestart,
    Stopped,
    OtherVersion,
}

impl Outcome {
    pub fn name(self) -> &'static str {
        match self {
            Outcome::None => "none",
            Outcome::Finished => "finished",
            Outcome::Failed => "failed",
            Outcome::Crashed => "crashed",
            Outcome::Quit => "quit",
            Outcome::OsRestart => "os_restart",
            Outcome::Stopped => "stopped",
            Outcome::OtherVersion => "other_version",
        }
    }
}

/// `StartAttemptsOptions`.
#[derive(Clone, Debug)]
pub struct Options {
    pub user_data: PathBuf,
    pub crash_dumps: PathBuf,
    pub app_version: String,
    pub schema_version: i64,
    pub now: f64,
    pub booted_at: f64,
}

/// `StartAttemptsSummary` (also the `startAttempts` of the exported diagnostics).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub app_version: String,
    pub consecutive_failures: u64,
    pub last_failure: Option<Failure>,
    pub last_good_version: Option<String>,
    pub last_good_schema_version: Option<i64>,
    pub loop_version: Option<String>,
    pub previous_outcome: Outcome,
}

impl Summary {
    pub fn of(app_version: &str) -> Self {
        Self {
            app_version: app_version.to_owned(),
            consecutive_failures: 0,
            last_failure: None,
            last_good_version: None,
            last_good_schema_version: None,
            loop_version: None,
            previous_outcome: Outcome::None,
        }
    }

    /// The warning of `index.ts` after a start that did not finish.
    pub fn warning(&self) -> String {
        format!(
            "CodeBot {} did not finish its start {} times in a row (previous start: {}, last failure: {}).",
            self.app_version,
            self.consecutive_failures,
            self.previous_outcome.name(),
            self.last_failure.map_or("none", Failure::name)
        )
    }
}

/// `classify`.
fn classify(record: &Record, options: &Options) -> Outcome {
    let Some(attempt) = &record.attempt else { return Outcome::Finished };
    match attempt.state {
        AttemptState::Failed => Outcome::Failed,
        AttemptState::Quitting => Outcome::Quit,
        AttemptState::Starting if count_crash_dumps(&options.crash_dumps, attempt.started_at, options.now) > 0 => Outcome::Crashed,
        AttemptState::Starting if attempt.os_shutdown || options.booted_at > attempt.started_at => Outcome::OsRestart,
        AttemptState::Starting => Outcome::Stopped,
    }
}

/// `StartAttempts`: the attempt of this start.
pub struct StartAttempts {
    path: PathBuf,
    previous_outcome: Outcome,
    schema_version: i64,
    record: Record,
}

impl StartAttempts {
    /// `StartAttempts.begin`: reads the previous start and writes this one.
    pub fn begin(options: &Options) -> StartAttempts {
        let path = options.user_data.join(START_ATTEMPTS_FILE);
        let previous = std::fs::read_to_string(&path).ok().and_then(|text| decode(&text));
        let previous_outcome = previous.as_ref().map_or(Outcome::None, |record| classify(record, options));
        let counts = matches!(previous_outcome, Outcome::Failed | Outcome::Crashed);
        let same_version = previous.as_ref().is_some_and(|record| record.app_version == options.app_version);
        let previous_failure = previous
            .as_ref()
            .and_then(|record| record.attempt.as_ref())
            .and_then(|attempt| attempt.failure)
            .or((previous_outcome == Outcome::Crashed).then_some(Failure::Crash));
        let previous_failures = previous.as_ref().map_or(0, |record| record.consecutive_failures + u64::from(counts));
        let last_failure = if same_version && counts {
            previous_failure
        } else if same_version {
            previous.as_ref().and_then(|record| record.last_failure)
        } else {
            None
        };
        let loop_version = match &previous {
            Some(record) if previous_failures >= START_FAILURE_LIMIT => Some(record.app_version.clone()),
            Some(record) => record.loop_version.clone(),
            None => None,
        };
        let record = Record {
            version: 1,
            app_version: options.app_version.clone(),
            consecutive_failures: if same_version { previous_failures } else { 0 },
            last_failure,
            last_good_version: previous.as_ref().and_then(|record| record.last_good_version.clone()),
            last_good_schema_version: previous.as_ref().and_then(|record| record.last_good_schema_version),
            loop_version,
            attempt: Some(Attempt { started_at: options.now, state: AttemptState::Starting, failure: None, os_shutdown: false }),
        };
        let attempts = StartAttempts {
            path,
            previous_outcome: if same_version || previous.is_none() { previous_outcome } else { Outcome::OtherVersion },
            schema_version: options.schema_version,
            record,
        };
        attempts.write();
        attempts
    }

    /// `loopDetected`.
    pub fn loop_detected(&self) -> bool {
        self.record.consecutive_failures >= START_FAILURE_LIMIT
    }

    pub fn summary(&self) -> Summary {
        Summary {
            app_version: self.record.app_version.clone(),
            consecutive_failures: self.record.consecutive_failures,
            last_failure: self.record.last_failure,
            last_good_version: self.record.last_good_version.clone(),
            last_good_schema_version: self.record.last_good_schema_version,
            loop_version: self.record.loop_version.clone(),
            previous_outcome: self.previous_outcome,
        }
    }

    /// `failed`: only while the start runs (`crash` is not given here: the next start finds it).
    pub fn failed(&mut self, failure: Failure) {
        if failure == Failure::Crash {
            return;
        }
        self.change_attempt(|attempt| attempt.state == AttemptState::Starting, |attempt| {
            attempt.state = AttemptState::Failed;
            attempt.failure = Some(failure);
        });
    }

    /// `quitting`: a quit during the start.
    pub fn quitting(&mut self) {
        self.change_attempt(|attempt| attempt.state == AttemptState::Starting, |attempt| attempt.state = AttemptState::Quitting);
    }

    /// `osShutdown`.
    pub fn os_shutdown(&mut self) {
        self.change_attempt(|_| true, |attempt| attempt.os_shutdown = true);
    }

    /// `finished`: the main page loaded. A loop version that is not newer than this version is cleared.
    pub fn finished(&mut self) {
        if self.record.attempt.is_none() {
            return;
        }
        self.record.consecutive_failures = 0;
        self.record.last_failure = None;
        self.record.last_good_version = Some(self.record.app_version.clone());
        self.record.last_good_schema_version = Some(self.schema_version);
        if self.record.loop_version.as_deref().is_some_and(|version| !is_newer_release(version, &self.record.app_version)) {
            self.record.loop_version = None;
        }
        self.record.attempt = None;
        self.write();
    }

    fn change_attempt(&mut self, when: impl FnOnce(&Attempt) -> bool, change: impl FnOnce(&mut Attempt)) {
        let Some(attempt) = self.record.attempt.as_mut().filter(|attempt| when(attempt)) else { return };
        change(attempt);
        self.write();
    }

    /// `#write`: `<file>.tmp` with mode 0600, then the rename. A failed write is ignored.
    fn write(&self) {
        let Ok(mut content) = serde_json::to_string(&self.record) else { return };
        content.push('\n');
        let _ = write_replacing(&self.path, content.as_bytes());
    }
}

/// `isNewerRelease`: true when both are SemVer versions and `candidate` is the newer one.
pub fn is_newer_release(candidate: &str, current: &str) -> bool {
    match (parse_release_version(candidate), parse_release_version(current)) {
        (Some(next), Some(now)) => compare_release_versions(&next, &now).is_gt(),
        _ => false,
    }
}

/// `isValidSemver`.
pub fn is_valid_semver(version: &str) -> bool {
    parse_release_version(version).is_some()
}

struct ReleaseVersion<'a> {
    parts: [u64; 3],
    prerelease: Vec<&'a str>,
}

/// `parseReleaseVersion` (the `SEMVER` expression: no leading zeros, a pre-release of dot-separated identifiers and an
/// ignored build part).
fn parse_release_version(version: &str) -> Option<ReleaseVersion<'_>> {
    let identifier = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    let numeric = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let no_leading_zero = |part: &str| part == "0" || !part.starts_with('0');
    let (rest, build) = match version.split_once('+') {
        Some((rest, build)) => (rest, Some(build)),
        None => (version, None),
    };
    if build.is_some_and(|build| !build.split('.').all(identifier)) {
        return None;
    }
    let (core, prerelease) = match rest.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (rest, None),
    };
    let numbers: Vec<&str> = core.split('.').collect();
    if numbers.len() != 3 || !numbers.iter().all(|part| numeric(part) && no_leading_zero(part)) {
        return None;
    }
    let prerelease: Vec<&str> = match prerelease {
        Some(text) => {
            let parts: Vec<&str> = text.split('.').collect();
            if !parts.iter().all(|part| identifier(part) && (!numeric(part) || no_leading_zero(part))) {
                return None;
            }
            parts
        }
        None => Vec::new(),
    };
    let mut parts = [0; 3];
    for (slot, part) in parts.iter_mut().zip(numbers) {
        *slot = part.parse().ok()?;
    }
    Some(ReleaseVersion { parts, prerelease })
}

/// `compareReleaseVersions`.
fn compare_release_versions(version: &ReleaseVersion<'_>, other: &ReleaseVersion<'_>) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let parts = version.parts.cmp(&other.parts);
    if parts != Ordering::Equal {
        return parts;
    }
    let (left, right) = (&version.prerelease, &other.prerelease);
    if left.is_empty() || right.is_empty() {
        return right.len().cmp(&left.len());
    }
    for (left, right) in left.iter().zip(right.iter()) {
        if left == right {
            continue;
        }
        let left_numeric = left.bytes().all(|byte| byte.is_ascii_digit());
        let right_numeric = right.bytes().all(|byte| byte.is_ascii_digit());
        return match (left_numeric, right_numeric) {
            (true, true) => left.parse::<u128>().unwrap_or(0).cmp(&right.parse::<u128>().unwrap_or(0)),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => left.cmp(right),
        };
    }
    left.len().cmp(&right.len())
}

/// `RELEASED_SCHEMA_VERSIONS`: for each released desktop version up to 0.72.0, the highest `codebot.db` schema version
/// that it can open (later versions write theirs in the start attempts file).
const RELEASED_SCHEMA_VERSIONS: &[(&str, i64)] = &[
    ("0.1.0", 0), ("0.1.1", 0), ("0.1.2", 0), ("0.1.3", 0), ("0.1.4", 0), ("0.1.5", 0), ("0.1.6", 0), ("0.1.7", 0),
    ("0.1.8", 0), ("0.1.9", 0), ("0.1.10", 0), ("0.1.11", 0), ("0.1.12", 3), ("0.1.13", 3), ("0.1.14", 3),
    ("0.1.15", 4), ("0.1.16", 4), ("0.1.17", 4), ("0.1.18", 4), ("0.1.19", 4), ("0.1.20", 4), ("0.1.21", 4),
    ("0.1.22", 4), ("0.2.0", 4), ("0.2.1", 6), ("0.3.0", 10), ("0.3.1", 10), ("0.3.2", 10), ("0.3.3", 10),
    ("0.3.4", 10), ("0.3.5", 10), ("0.4.0", 11), ("0.4.1", 11), ("0.4.2", 11), ("0.4.3", 11), ("0.5.0", 14),
    ("0.6.0", 14), ("0.6.1", 14), ("0.7.0", 17), ("0.8.0", 19), ("0.9.0", 19), ("0.10.0", 20), ("0.10.1", 20),
    ("0.11.0", 20), ("0.12.0", 20), ("0.13.0", 20), ("0.14.0", 20), ("0.14.1", 20), ("0.15.0", 20), ("0.15.1", 20),
    ("0.15.2", 20), ("0.15.3", 20), ("0.16.0", 20), ("0.17.0", 21), ("0.18.0", 21), ("0.19.0", 21), ("0.20.0", 21),
    ("0.20.1", 21), ("0.21.0", 21), ("0.21.1", 21), ("0.21.2", 21), ("0.22.0", 22), ("0.23.0", 22), ("0.24.0", 23),
    ("0.25.0", 23), ("0.25.1", 23), ("0.25.2", 23), ("0.26.0", 23), ("0.27.0", 24), ("0.28.0", 26), ("0.29.0", 26),
    ("0.30.0", 27), ("0.31.0", 28), ("0.32.0", 29), ("0.33.0", 30), ("0.34.0", 31), ("0.34.1", 31), ("0.35.0", 32),
    ("0.35.1", 32), ("0.35.2", 32), ("0.36.0", 32), ("0.37.0", 33), ("0.38.0", 33), ("0.38.1", 36), ("0.38.2", 36),
    ("0.39.0", 36), ("0.39.1", 36), ("0.40.0", 37), ("0.41.0", 40), ("0.42.0", 40), ("0.43.0", 43), ("0.44.0", 43),
    ("0.44.1", 43), ("0.44.2", 43), ("0.44.3", 43), ("0.45.0", 44), ("0.46.0", 44), ("0.47.0", 44), ("0.47.1", 44),
    ("0.48.0", 44), ("0.48.1", 44), ("0.48.2", 44), ("0.49.0", 45), ("0.50.0", 46), ("0.51.0", 46), ("0.51.1", 46),
    ("0.52.0", 47), ("0.52.1", 47), ("0.53.0", 47), ("0.53.1", 47), ("0.53.2", 47), ("0.54.0", 47), ("0.55.0", 47),
    ("0.56.0", 47), ("0.57.0", 48), ("0.58.0", 49), ("0.59.0", 50), ("0.60.0", 53), ("0.61.0", 55), ("0.62.0", 57),
    ("0.63.0", 58), ("0.64.0", 58), ("0.65.0", 58), ("0.66.0", 59), ("0.67.0", 60), ("0.67.1", 60), ("0.68.0", 60),
    ("0.69.0", 61), ("0.70.0", 61), ("0.71.0", 61), ("0.72.0", 63),
];

/// `readDatabaseSchemaVersion`: 0 without a database, None when it cannot be read or has no migration table.
pub fn read_database_schema_version(user_data: &Path) -> Option<i64> {
    let path = user_data.join("codebot.db");
    if !path.exists() {
        return Some(0);
    }
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = rusqlite::Connection::open_with_flags(&path, flags).ok()?;
    let table: Option<i64> = db
        .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'", [], |row| row.get(0))
        .ok();
    table?;
    db.query_row("SELECT MAX(version) AS version FROM schema_migrations", [], |row| row.get::<_, Option<i64>>(0)).ok().flatten()
}

/// `compatiblePreviousRelease`: the last good version when it can open the database, else None (the latest version).
pub fn compatible_previous_release(summary: &Summary, database_schema_version: Option<i64>, app_schema_version: i64) -> Option<String> {
    let version = summary.last_good_version.as_deref().filter(|version| !version.is_empty())?;
    if version == summary.app_version || !is_valid_semver(version) {
        return None;
    }
    let opens = summary
        .last_good_schema_version
        .or_else(|| RELEASED_SCHEMA_VERSIONS.iter().find(|(released, _)| *released == version).map(|(_, schema)| *schema))?;
    (opens >= database_schema_version.unwrap_or(app_schema_version)).then(|| version.to_owned())
}

/// The attempts of this start (set at the start of the app that holds the data folder).
static ATTEMPTS: Mutex<Option<StartAttempts>> = Mutex::new(None);

fn with_attempts<T>(work: impl FnOnce(&mut StartAttempts) -> T) -> Option<T> {
    ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(work)
}

/// The start of the app (`index.ts`, after the run marker): this attempt, and the warning about the previous ones.
pub fn begin(user_data: &Path, app_version: &str) {
    let options = Options {
        user_data: user_data.to_path_buf(),
        crash_dumps: user_data.join(super::run_marker::CRASH_DUMPS_FOLDER),
        app_version: app_version.to_owned(),
        schema_version: codebot_db::schema::latest_schema_version(),
        now: super::run_marker::now_millis(),
        booted_at: super::run_marker::booted_at_millis(),
    };
    let attempts = StartAttempts::begin(&options);
    let summary = attempts.summary();
    *ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(attempts);
    if summary.consecutive_failures > 0 {
        tracing::warn!("{}", summary.warning());
        // macOS does not bring back the windows of a start that failed (`ApplePersistenceIgnoreState`).
        #[cfg(target_os = "macos")]
        ignore_saved_window_state();
    }
}

/// `systemPreferences.registerDefaults({ ApplePersistenceIgnoreState: true })`.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn ignore_saved_window_state() {
    use objc2_foundation::{NSDictionary, NSNumber, NSString, NSUserDefaults};
    let key = NSString::from_str("ApplePersistenceIgnoreState");
    let value = NSNumber::new_bool(true);
    let object: &objc2::runtime::AnyObject = &value;
    let defaults = NSDictionary::from_slices(&[&*key], &[object]);
    // SAFETY: a dictionary of property-list values (a string key, a number).
    unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };
}

/// The summary when this start is in a start loop (`recoverFromStartLoop`), else None.
pub fn in_loop() -> Option<Summary> {
    with_attempts(|attempts| attempts.loop_detected().then(|| attempts.summary())).flatten()
}

pub fn summary() -> Option<Summary> {
    with_attempts(|attempts| attempts.summary())
}

/// `startAttempts.failed(...)`. Safe in the panic hook: it does not wait for a lock that this thread holds.
pub fn failed(failure: Failure) {
    let Ok(mut attempts) = ATTEMPTS.try_lock() else { return };
    if let Some(attempts) = attempts.as_mut() {
        attempts.failed(failure);
    }
}

/// `startAttempts.quitting()` (`recordExit`).
pub fn quitting() {
    with_attempts(StartAttempts::quitting);
}

/// `startAttempts.osShutdown()`.
pub fn os_shutdown() {
    with_attempts(StartAttempts::os_shutdown);
}

/// `startAttempts.finished()`: the main page loaded.
pub fn finished() {
    with_attempts(StartAttempts::finished);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn options(dir: &Path, version: &str, now: f64, booted_at: f64) -> Options {
        Options {
            user_data: dir.to_path_buf(),
            crash_dumps: dir.join("Crashpad"),
            app_version: version.into(),
            schema_version: 70,
            now,
            booted_at,
        }
    }

    fn read(dir: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join(START_ATTEMPTS_FILE)).unwrap()).unwrap()
    }

    fn write(dir: &Path, record: &serde_json::Value) {
        std::fs::write(dir.join(START_ATTEMPTS_FILE), format!("{record}\n")).unwrap();
    }

    #[test]
    fn a_first_start_and_its_finish_have_the_electron_shape() {
        let dir = tempfile::tempdir().unwrap();
        let mut attempts = StartAttempts::begin(&options(dir.path(), "1.0.0", 1_000.0, 0.0));
        assert_eq!(
            std::fs::read_to_string(dir.path().join(START_ATTEMPTS_FILE)).unwrap(),
            "{\"version\":1,\"appVersion\":\"1.0.0\",\"consecutiveFailures\":0,\"lastFailure\":null,\"lastGoodVersion\":null,\"lastGoodSchemaVersion\":null,\"loopVersion\":null,\"attempt\":{\"startedAt\":1000,\"state\":\"starting\",\"failure\":null,\"osShutdown\":false}}\n"
        );
        assert_eq!(attempts.summary().previous_outcome, Outcome::None);
        assert!(!attempts.loop_detected());
        attempts.finished();
        assert_eq!(
            read(dir.path()),
            json!({"version":1,"appVersion":"1.0.0","consecutiveFailures":0,"lastFailure":null,"lastGoodVersion":"1.0.0","lastGoodSchemaVersion":70,"loopVersion":null,"attempt":null})
        );
        let next = StartAttempts::begin(&options(dir.path(), "1.0.0", 2_000.0, 0.0));
        assert_eq!(next.summary().previous_outcome, Outcome::Finished);
        assert_eq!(next.summary().consecutive_failures, 0);
    }

    #[test]
    fn three_failed_starts_in_a_row_are_a_loop() {
        let dir = tempfile::tempdir().unwrap();
        for (round, failure) in [Failure::Error, Failure::Exception, Failure::Error].into_iter().enumerate() {
            let mut attempts = StartAttempts::begin(&options(dir.path(), "1.0.0", 1_000.0, 0.0));
            assert_eq!(attempts.summary().consecutive_failures, round as u64);
            assert!(!attempts.loop_detected());
            attempts.failed(failure);
            // Only the first failure of a start counts; a crash is never given here.
            attempts.failed(Failure::Exception);
            attempts.quitting();
            assert_eq!(read(dir.path())["attempt"]["state"], "failed");
            assert_eq!(read(dir.path())["attempt"]["failure"], failure.name());
        }
        let mut attempts = StartAttempts::begin(&options(dir.path(), "1.0.0", 1_000.0, 0.0));
        let summary = attempts.summary();
        assert!(attempts.loop_detected());
        assert_eq!(summary.consecutive_failures, 3);
        assert_eq!(summary.last_failure, Some(Failure::Error));
        assert_eq!(summary.loop_version.as_deref(), Some("1.0.0"));
        assert_eq!(summary.warning(), "CodeBot 1.0.0 did not finish its start 3 times in a row (previous start: failed, last failure: error).");
        // The finish of a later start of the same version clears the loop.
        attempts.finished();
        assert_eq!(read(dir.path())["loopVersion"], serde_json::Value::Null);
    }

    #[test]
    fn the_previous_start_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let starting = |started_at: f64, os_shutdown: bool| {
            json!({"version":1,"appVersion":"1.0.0","consecutiveFailures":1,"lastFailure":"exception","lastGoodVersion":"0.9.0","attempt":{"startedAt":started_at,"state":"starting","failure":null,"osShutdown":os_shutdown}})
        };
        // Stopped (killed): it does not count, the last failure stays.
        write(dir.path(), &starting(1_000.0, false));
        let summary = StartAttempts::begin(&options(dir.path(), "1.0.0", 5_000.0, 0.0)).summary();
        assert_eq!((summary.previous_outcome, summary.consecutive_failures, summary.last_failure), (Outcome::Stopped, 1, Some(Failure::Exception)));
        assert_eq!(summary.last_good_version.as_deref(), Some("0.9.0"));
        // The operating system restarted, or it shut down.
        write(dir.path(), &starting(1_000.0, false));
        assert_eq!(StartAttempts::begin(&options(dir.path(), "1.0.0", 5_000.0, 2_000.0)).summary().previous_outcome, Outcome::OsRestart);
        write(dir.path(), &starting(1_000.0, true));
        assert_eq!(StartAttempts::begin(&options(dir.path(), "1.0.0", 5_000.0, 0.0)).summary().previous_outcome, Outcome::OsRestart);
        // A crash dump since the start: crashed, it counts as a crash.
        let now = crate::features::run_marker::now_millis();
        write(dir.path(), &starting(now - 60_000.0, false));
        std::fs::create_dir_all(dir.path().join("Crashpad").join("completed")).unwrap();
        std::fs::write(dir.path().join("Crashpad").join("completed").join("x.dmp"), b"x").unwrap();
        let summary = StartAttempts::begin(&options(dir.path(), "1.0.0", now + 60_000.0, 0.0)).summary();
        assert_eq!((summary.previous_outcome, summary.consecutive_failures, summary.last_failure), (Outcome::Crashed, 2, Some(Failure::Crash)));
        // A quit during the start.
        let mut quit = starting(1_000.0, false);
        quit["attempt"]["state"] = "quitting".into();
        write(dir.path(), &quit);
        assert_eq!(StartAttempts::begin(&options(dir.path(), "1.0.0", 5_000.0, 0.0)).summary().previous_outcome, Outcome::Quit);
        // Another version: the count starts again, the loop version stays.
        let mut other = starting(1_000.0, false);
        other["attempt"]["state"] = "failed".into();
        other["attempt"]["failure"] = "error".into();
        other["consecutiveFailures"] = 2.into();
        write(dir.path(), &other);
        let summary = StartAttempts::begin(&options(dir.path(), "1.1.0", 5_000.0, 0.0)).summary();
        assert_eq!(
            (summary.previous_outcome, summary.consecutive_failures, summary.last_failure, summary.loop_version.as_deref()),
            (Outcome::OtherVersion, 0, None, Some("1.0.0"))
        );
        // A newer version that finishes keeps a loop version that is newer than it.
        let mut attempts = StartAttempts::begin(&options(dir.path(), "1.0.5", 5_000.0, 0.0));
        attempts.record.loop_version = Some("1.1.0".into());
        attempts.finished();
        assert_eq!(read(dir.path())["loopVersion"], "1.1.0");
    }

    #[test]
    fn invalid_files_are_no_previous_start() {
        let dir = tempfile::tempdir().unwrap();
        for text in [
            "{",
            "{\"version\":1}",
            "{\"version\":1,\"appVersion\":\"1.0.0\",\"consecutiveFailures\":-1,\"lastFailure\":null,\"lastGoodVersion\":null,\"attempt\":null}",
            "{\"version\":1,\"appVersion\":\"1.0.0\",\"consecutiveFailures\":1.5,\"lastFailure\":null,\"lastGoodVersion\":null,\"attempt\":null}",
            "{\"version\":1,\"appVersion\":\"1.0.0\",\"consecutiveFailures\":1,\"lastFailure\":\"other\",\"lastGoodVersion\":null,\"attempt\":null}",
        ] {
            std::fs::write(dir.path().join(START_ATTEMPTS_FILE), text).unwrap();
            assert_eq!(StartAttempts::begin(&options(dir.path(), "1.0.0", 1.0, 0.0)).summary().previous_outcome, Outcome::None, "{text}");
        }
        // The optional keys may be missing.
        std::fs::write(
            dir.path().join(START_ATTEMPTS_FILE),
            "{\"version\":1,\"appVersion\":\"1.0.0\",\"consecutiveFailures\":0,\"lastFailure\":null,\"lastGoodVersion\":\"0.9.0\",\"attempt\":null}",
        )
        .unwrap();
        assert_eq!(StartAttempts::begin(&options(dir.path(), "1.0.0", 1.0, 0.0)).summary().previous_outcome, Outcome::Finished);
    }

    #[test]
    fn release_versions_compare_as_in_typescript() {
        assert!(is_newer_release("1.0.1", "1.0.0"));
        assert!(is_newer_release("1.0.0", "1.0.0-beta.2"));
        assert!(is_newer_release("1.0.0-beta.11", "1.0.0-beta.2"));
        assert!(is_newer_release("1.0.0-beta", "1.0.0-alpha.9"));
        assert!(is_newer_release("1.0.0-alpha.beta", "1.0.0-alpha.1"));
        assert!(is_newer_release("1.0.0-alpha.1", "1.0.0-alpha"));
        assert!(is_newer_release("0.10.0", "0.9.9"));
        assert!(!is_newer_release("1.0.0", "1.0.0+build"));
        assert!(!is_newer_release("1.0.0", "1.0.0"));
        assert!(!is_newer_release("1.0", "0.9.0"));
        assert!(!is_newer_release("01.0.0", "0.9.0"));
        assert!(!is_newer_release("1.0.0-01", "0.9.0"));
        assert!(!is_newer_release("v1.0.0", "0.9.0"));
        assert!(is_valid_semver("1.2.3-rc.1+abc.5"));
        assert!(!is_valid_semver("1.2.3-"));
        assert!(!is_valid_semver("1.2.3+"));
    }

    #[test]
    fn the_previous_release_must_open_the_database() {
        let summary = |last_good: Option<&str>, schema: Option<i64>| Summary {
            app_version: "0.80.0".into(),
            consecutive_failures: 3,
            last_failure: Some(Failure::Error),
            last_good_version: last_good.map(str::to_owned),
            last_good_schema_version: schema,
            loop_version: None,
            previous_outcome: Outcome::Failed,
        };
        assert_eq!(compatible_previous_release(&summary(Some("0.79.0"), Some(70)), Some(70), 72).as_deref(), Some("0.79.0"));
        assert_eq!(compatible_previous_release(&summary(Some("0.79.0"), Some(70)), Some(71), 72), None);
        assert_eq!(compatible_previous_release(&summary(Some("0.79.0"), Some(72)), None, 72).as_deref(), Some("0.79.0"));
        // The released table for the versions that wrote no schema version.
        assert_eq!(compatible_previous_release(&summary(Some("0.72.0"), None), Some(63), 72).as_deref(), Some("0.72.0"));
        assert_eq!(compatible_previous_release(&summary(Some("0.72.0"), None), Some(64), 72), None);
        assert_eq!(compatible_previous_release(&summary(Some("0.73.0"), None), Some(1), 72), None);
        assert_eq!(compatible_previous_release(&summary(Some("0.80.0"), Some(80)), Some(1), 72), None);
        assert_eq!(compatible_previous_release(&summary(Some("next"), Some(80)), Some(1), 72), None);
        assert_eq!(compatible_previous_release(&summary(None, Some(80)), Some(1), 72), None);
    }

    #[test]
    fn the_database_schema_version_is_read_without_change() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_database_schema_version(dir.path()), Some(0));
        let db = rusqlite::Connection::open(dir.path().join("codebot.db")).unwrap();
        db.execute_batch("CREATE TABLE other (id INTEGER)").unwrap();
        assert_eq!(read_database_schema_version(dir.path()), None);
        db.execute_batch("CREATE TABLE schema_migrations (version INTEGER, applied_at TEXT)").unwrap();
        assert_eq!(read_database_schema_version(dir.path()), None);
        db.execute_batch("INSERT INTO schema_migrations VALUES (61, 'a'), (63, 'b')").unwrap();
        assert_eq!(read_database_schema_version(dir.path()), Some(63));
        std::fs::write(dir.path().join("codebot.db"), b"not a database").unwrap();
        assert_eq!(read_database_schema_version(dir.path()), None);
    }

    #[test]
    fn the_tables_and_texts_are_those_of_typescript() {
        let root = format!("{}/../..", env!("CARGO_MANIFEST_DIR"));
        let released = std::fs::read_to_string(format!("{root}/src/main/released-schema-versions.ts")).unwrap();
        let entries: Vec<(String, i64)> = released
            .lines()
            .filter_map(|line| {
                let (version, schema) = line.trim().strip_prefix('"')?.split_once("\": ")?;
                Some((version.to_owned(), schema.trim_end_matches(',').parse().ok()?))
            })
            .collect();
        let ported: Vec<(String, i64)> = RELEASED_SCHEMA_VERSIONS.iter().map(|(version, schema)| ((*version).to_owned(), *schema)).collect();
        assert_eq!(ported, entries);
        let source = std::fs::read_to_string(format!("{root}/src/main/start-attempts.ts")).unwrap();
        for line in [
            "export const START_ATTEMPTS_FILE = \"codebot-start-attempts-v1.json\";",
            "const START_FAILURE_LIMIT = 3;",
            "if (countCrashDumps(options.crashDumpsPath, attempt.startedAt, options.now) > 0) return \"crashed\";",
            "if (attempt.osShutdown || options.bootedAt > attempt.startedAt) return \"os_restart\";",
        ] {
            assert!(source.contains(line), "{line}");
        }
        let index = std::fs::read_to_string(format!("{root}/src/main/index.ts")).unwrap();
        assert!(index.contains("`CodeBot ${attempts.appVersion} did not finish its start ${attempts.consecutiveFailures} times in a row (previous start: ${attempts.previousOutcome}, last failure: ${attempts.lastFailure ?? \"none\"}).`"));
    }
}
