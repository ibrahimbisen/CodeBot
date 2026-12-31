//! The `update:*` channels of the Tauri shell: a port of Electron's `src/main/update-service.ts` (the update service),
//! `idle-restart.ts` (the restart when idle), the local part of `requested-update.ts` (the automatic install, the
//! scheduled restart and the preference) and `update-readiness.ts` (what a restart would stop), with the handlers of
//! `ipc/update-handlers.ts`. The minimum version comes from `features::required_update`.
//!
//! Same as Electron: the phases and their order, the progress in percent (0 to 100), the error codes and the catalog
//! texts, the first check 12 s after the start and one check per hour, the time limits of the busy phases (check 90 s,
//! a download without progress 120 s, install 300 s), a check while an update is ready looks for a newer release,
//! the automatic download, the automatic install (`autoInstall`) at a random time in the next 30 minutes and only when
//! no work runs, the restart when idle (new routine runs wait, `routine-hold.json`), the install refusals (other
//! sessions of the app on macOS, a read-only app location, a moved AppImage), the install record of macOS
//! (`update-install.json`, "The last restart did not install the update") and the diagnostics file
//! `<data>/logs/update/update.log`.
//!
//! Not ported, because the Tauri app does not have them yet: host-managed updates (`managedByHost`, the host update
//! coordinator), the staged rollout of electron-updater, the manual download of unsigned macOS builds, and
//! `requestWhenIdle`. An owner or admin of this server starts an update from
//! another computer through the Team API (`crate::host_update`: [`Updates::request_from_member`],
//! [`Updates::change_settings`]).
//!
//! The machine is generic over [`Backend`] and [`Host`], so every rule is tested with fakes. The real backend is
//! `tauri-plugin-updater` (cargo feature `updater`, see [`shell_backend`]); a test runs it against a local mock feed.
//! Without a backend the status is `unsupported`, as Electron's disabled updater.
//!
//! The Tauri updater cannot update an existing Electron install (different manifest and signature, 69bec9a41:docs/rust-migration/
//! status/p3-tauri.md "Updater plan", decision D6): the first Tauri build is installed by hand or by one last Electron
//! update.
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, watch};

/// The English catalog texts (`packages/i18n/src/messages/en/error/update.ts`, `appUpdate.ts`); a test compares them.
pub mod text {
    pub const UNSUPPORTED: &str = "Updates are available in installed desktop builds.";
    pub const NOT_READY: &str = "An update is not ready to install.";
    pub const RESTART_FAILED: &str = "CodeBot could not restart to install the update.";
    pub const DOWNLOAD_STALLED: &str = "The update download stopped responding. Try again.";
    pub const INSTALL_FAILED: &str = "Could not install the update. Quit and reopen CodeBot, then try again.";
    pub const NOT_INSTALLED: &str = "The last restart did not install the update. Restart to try again.";
    pub const DOWNLOAD_FAILED: &str = "Could not download the update. Try again.";
    pub const SIGNATURE_NOT_CONFIRMED: &str = "CodeBot could not verify the update. Try again. If this error continues, download CodeBot from github.com/ibrahimbisen/CodeBot/releases.";
    pub const CHECK_FAILED: &str = "Could not check for updates. Try again.";
    pub const CHECK_STALLED: &str = "The update check stopped responding. Try again.";
    pub const CHECK_OFFLINE: &str =
        "Could not reach the update service. Check your internet connection, then try again.";
    pub const CHECK_UNAVAILABLE: &str =
        "The update service did not answer. CodeBot tries again on its own in a few minutes.";
    pub const CHECK_NO_RELEASE: &str =
        "No published update was found for this platform. CodeBot tries again on its own in a few minutes.";
    pub const MANAGED_BY_NIX: &str = "Nix installs updates for this copy of CodeBot. Update it with Nix.";
    pub const SIBLING_SESSION: &str = "Another CodeBot session is still running from this application. Stop CodeBot in every other macOS user account first, then install the update again.";
    pub const SIBLING_SESSION_SAME_ACCOUNT: &str =
        "Another CodeBot process is still running in this user account. Quit it, then install the update again.";
    pub const SIBLING_CHECK_FAILED: &str =
        "Could not verify other CodeBot sessions. Try again before installing.";
    pub const READ_ONLY_LOCATION: &str = "CodeBot cannot install updates from this location. Quit CodeBot. In Finder, drag CodeBot into the Applications folder (if it is already there, drag it out and back in). Then open CodeBot and install the update again.";
    pub const APP_IMAGE_MISSING: &str = "CodeBot cannot install the update because its AppImage file was moved, renamed or replaced. Quit CodeBot, then open the AppImage file again.";
    pub const APP_IMAGE_READ_ONLY: &str = "CodeBot cannot install updates in the folder of its AppImage file. Quit CodeBot, move the AppImage file to a folder in your home folder, then open it and install the update again.";
    pub const REMOTE_DISABLED: &str = "Updates from server admins are turned off on this computer.";
    pub const RESTART_STARTED: &str = "CodeBot is already restarting to install the update.";
    pub const ALREADY_RESTARTING: &str = "CodeBot is already restarting.";
    pub const NO_SERVER: &str = crate::features::update_feed::NO_SERVER;
    /// `parseUpdatePreference` and `parseIdleRestartTarget` (`src/main/ipc/app-inputs.ts`).
    pub const PREFERENCE_REQUIRED: &str = "Update preference is required.";
    pub const TARGET_REQUIRED: &str = "A restart target is required.";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Idle,
    Checking,
    Available,
    Downloading,
    Ready,
    Installing,
    UpToDate,
    Error,
    Unsupported,
}

impl Phase {
    /// `isUpdateBusyPhase`.
    fn busy(self) -> bool {
        matches!(self, Self::Checking | Self::Downloading | Self::Installing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)] // The names are the wire codes (`check_failed`, ...) of UpdateStatus.
pub enum FailureCode {
    CheckFailed,
    DownloadFailed,
    InstallFailed,
}

/// `UpdateRestartMode` (`now` comes with a member's request, SRV2's host channels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartMode {
    WhenIdle,
    /// A member asked to restart at once (`host-update-v1` `start` with `restart: "now"`): the work is not waited for.
    Now,
}

/// `ScheduledUpdateRestart`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledRestart {
    pub requested_by: Option<String>,
    pub mode: RestartMode,
    pub waiting_for: Vec<String>,
}

/// `IdleRestartTarget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IdleTarget {
    Relaunch,
    Update,
}

impl IdleTarget {
    fn name(self) -> &'static str {
        match self {
            Self::Relaunch => "relaunch",
            Self::Update => "update",
        }
    }
}

/// `IdleRestart` (the status of the restart when idle).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleRestart {
    pub target: IdleTarget,
    pub waiting_for: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// `UpdateStatus` of `packages/contracts/src/ipc-app-auth.ts` (`managedByHost` and `stagedVersion` are never set here;
/// they are left out as in Electron).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub phase: Phase,
    pub current_version: String,
    pub available_version: Option<String>,
    pub progress: Option<u32>,
    pub checked_at: Option<String>,
    pub message: Option<String>,
    pub error_code: Option<FailureCode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduled_restart: Option<ScheduledRestart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_restart: Option<IdleRestart>,
    /// The minimum version of the update server while this app is older: the page shows "Update required".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_version: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preference {
    pub auto_download: bool,
    pub allow_remote_updates: bool,
    pub auto_install: bool,
}

impl Default for Preference {
    /// Same defaults as `update-preference-store.ts` (`DEFAULT_PREFERENCE`): download in the background, allow remote
    /// updates, ask before installing.
    fn default() -> Self {
        Self { auto_download: true, allow_remote_updates: true, auto_install: false }
    }
}

/// `UpdatePreferenceChange`: the switches that the call names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreferenceChange {
    pub auto_download: Option<bool>,
    pub allow_remote_updates: Option<bool>,
    pub auto_install: Option<bool>,
}

impl PreferenceChange {
    fn apply(self, preference: &mut Preference) {
        if let Some(value) = self.auto_download {
            preference.auto_download = value;
        }
        if let Some(value) = self.allow_remote_updates {
            preference.allow_remote_updates = value;
        }
        if let Some(value) = self.auto_install {
            preference.auto_install = value;
        }
    }
}

/// `parseUpdatePreference` (`parseSwitches`): an object with at least one of the three switches; each named switch is
/// a boolean.
pub fn parse_preference_change(input: &Value) -> Result<PreferenceChange, String> {
    let object = input.as_object().ok_or(text::PREFERENCE_REQUIRED)?;
    let mut change = PreferenceChange::default();
    for (key, field) in [
        ("autoDownload", &mut change.auto_download),
        ("allowRemoteUpdates", &mut change.allow_remote_updates),
        ("autoInstall", &mut change.auto_install),
    ] {
        match object.get(key) {
            None => {}
            Some(Value::Bool(value)) => *field = Some(*value),
            Some(_) => return Err(text::PREFERENCE_REQUIRED.into()),
        }
    }
    if change == PreferenceChange::default() {
        return Err(text::PREFERENCE_REQUIRED.into());
    }
    Ok(change)
}

/// `parseIdleRestartTarget`.
pub fn parse_idle_target(input: &Value) -> Result<IdleTarget, String> {
    match input.as_str() {
        Some("relaunch") => Ok(IdleTarget::Relaunch),
        Some("update") => Ok(IdleTarget::Update),
        _ => Err(text::TARGET_REQUIRED.into()),
    }
}

/// `RestartReadinessInput` (`update-readiness.ts`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadinessInput {
    pub agent_work: Vec<String>,
    pub host_blockers: Vec<String>,
    pub active_browser_controls: usize,
    pub active_file_transfers: bool,
    pub voice_in_use: bool,
    pub terminal_command: bool,
    pub updater_busy: bool,
    pub initialization_pending: bool,
}

/// `RestartReadiness`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Readiness {
    pub safe_to_restart: bool,
    pub reasons: Vec<String>,
}

/// `checkRestartReadiness`.
pub fn check_restart_readiness(input: ReadinessInput) -> Readiness {
    let mut reasons = input.agent_work;
    reasons.extend(input.host_blockers);
    if input.active_browser_controls > 0 {
        reasons.push("browser-control".into());
    }
    if input.active_file_transfers {
        reasons.push("file-transfer".into());
    }
    if input.voice_in_use {
        reasons.push("voice".into());
    }
    if input.terminal_command && !reasons.iter().any(|reason| reason == "terminal") {
        reasons.push("terminal".into());
    }
    if input.updater_busy {
        reasons.push("update-operation".into());
    }
    if input.initialization_pending {
        reasons.push("initialization".into());
    }
    Readiness { safe_to_restart: reasons.is_empty(), reasons }
}

/// How long a restart waits until the agents tell their work.
const WORK_ANSWER_LIMIT: Duration = Duration::from_secs(60);

/// The work that the agents tell. An agent service that stands still tells nothing, and the restart is what ends that:
/// without the limit no restart and no update came through on such a computer.
async fn answered_work(work: impl Future<Output = Vec<String>>) -> Vec<String> {
    tokio::time::timeout(WORK_ANSWER_LIMIT, work).await.unwrap_or_else(|_| {
        tracing::warn!("The agents do not answer. The restart does not wait for their work.");
        Vec::new()
    })
}

/// `[...new Set(reasons)]`.
fn unique(reasons: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(reasons.len());
    for reason in reasons {
        if !out.contains(&reason) {
            out.push(reason);
        }
    }
    out
}

/// A failure of the updater backend, with the fields that Electron reads from electron-updater's errors (`code`,
/// `statusCode`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendError {
    pub message: String,
    pub code: Option<String>,
    pub status: Option<u16>,
}

impl From<String> for BackendError {
    fn from(message: String) -> Self {
        Self { message, ..Self::default() }
    }
}

impl From<&str> for BackendError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

const OFFLINE_ERROR_CODES: [&str; 12] = [
    "EAI_AGAIN",
    "ECONNABORTED",
    "ECONNREFUSED",
    "ECONNRESET",
    "EHOSTUNREACH",
    "ENETDOWN",
    "ENETUNREACH",
    "ENOTFOUND",
    "EPIPE",
    "ETIMEDOUT",
    "ERR_INTERNET_DISCONNECTED",
    "ERR_NAME_NOT_RESOLVED",
];
const NO_RELEASE_ERROR_CODES: [&str; 3] =
    ["ERR_UPDATER_CHANNEL_FILE_NOT_FOUND", "ERR_UPDATER_NO_PUBLISHED_VERSIONS", "ERR_UPDATER_INVALID_RELEASE_FEED"];

/// `describeCheckFailure`.
pub fn describe_check_failure(error: &BackendError) -> &'static str {
    let code = error.code.as_deref().unwrap_or("");
    let text = format!("{code} {}", error.message);
    if OFFLINE_ERROR_CODES.iter().any(|candidate| text.contains(candidate)) {
        return text::CHECK_OFFLINE;
    }
    if NO_RELEASE_ERROR_CODES.contains(&code) {
        return text::CHECK_NO_RELEASE;
    }
    if error.status.is_some_and(|status| status == 429 || status >= 500) {
        return text::CHECK_UNAVAILABLE;
    }
    if code == "ERR_UPDATER_LATEST_VERSION_NOT_FOUND" {
        return text::CHECK_UNAVAILABLE;
    }
    text::CHECK_FAILED
}

/// `downloadFailureMessage`: a signature that is not accepted has its own text.
fn download_failure_message(error: &BackendError) -> Option<&'static str> {
    (error.code.as_deref() == Some("ERR_UPDATER_INVALID_SIGNATURE")).then_some(text::SIGNATURE_NOT_CONFIRMED)
}

/// `errorMessage`.
fn error_message(code: FailureCode) -> &'static str {
    match code {
        FailureCode::DownloadFailed => text::DOWNLOAD_FAILED,
        FailureCode::InstallFailed => text::INSTALL_FAILED,
        FailureCode::CheckFailed => text::CHECK_FAILED,
    }
}

/// `clampProgress`: percent, rounded, 0 to 100.
fn clamp_progress(percent: f64) -> Option<u32> {
    percent.is_finite().then(|| percent.round().clamp(0.0, 100.0) as u32)
}

/// What the machine needs from an updater (electron-updater's adapter in Electron).
pub trait Backend: Send + Sync + 'static {
    /// The newest version when it is newer than the running one.
    fn check(&self) -> impl Future<Output = Result<Option<String>, BackendError>> + Send;
    /// Downloads the update that `check` found (and checks its signature); `progress` gets the percent (0 to 100).
    fn download(&self, progress: &(dyn Fn(f64) + Sync)) -> impl Future<Output = Result<(), BackendError>> + Send;
    /// `quitAndInstall(false, true)`: installs the downloaded update, then the app starts again.
    fn install(&self) -> impl Future<Output = Result<(), BackendError>> + Send;
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Another process of the app (`CodeBotSiblingInstance`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sibling {
    pub pid: u32,
    pub uid: u32,
}

/// What the machine needs from the app around it.
pub trait Host: Send + Sync + 'static {
    /// `update:event` to the app windows (`forwardUpdateStatus`).
    fn status_changed(&self, status: &Status);
    /// `update:preference-event` to the app windows (`forwardUpdatePreference`).
    fn preference_changed(&self, preference: &Preference);
    /// The inputs of `describeRestartReadiness` without `updaterBusy` (the machine adds it).
    fn readiness(&self) -> BoxFuture<'_, ReadinessInput>;
    /// `prepareForUpdateInstall`: the quit is for the update.
    fn before_install(&self) -> BoxFuture<'_, Result<(), String>>;
    fn install_failed(&self);
    /// `checkSiblingInstances` (a packaged macOS app only); the error is the text of the refusal.
    fn siblings(&self) -> BoxFuture<'_, Result<Vec<Sibling>, String>>;
    /// The restart when idle with the target `relaunch` (`relaunchApp` when packaged, then `app.quit()`).
    fn relaunch(&self);
    /// `service.holdRoutines()`.
    fn hold_routines(&self);
    /// `service.releaseRoutines()`.
    fn release_routines(&self);
    /// `Math.random()` for the spread of the automatic restarts.
    fn random(&self) -> f64;
}

/// The time rules (`UpdateServiceOptions` and the `RequestedUpdate`, `IdleRestart` options); tests make them short.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub initial_check: Duration,
    pub check_interval: Duration,
    pub check_timeout: Duration,
    pub download_stall: Duration,
    pub install_timeout: Duration,
    /// The poll of both restarts (`DEFAULT_POLL_MS`).
    pub poll: Duration,
    /// `DEFAULT_GRACE_MS` of the scheduled restart.
    pub grace: Duration,
    /// `AUTOMATIC_RESTART_SPREAD_MS`.
    pub automatic_spread: Duration,
    pub keep_ready: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            initial_check: Duration::from_millis(12_000),
            check_interval: Duration::from_millis(60 * 60 * 1_000),
            check_timeout: Duration::from_millis(90_000),
            download_stall: Duration::from_millis(120_000),
            install_timeout: Duration::from_millis(300_000),
            poll: Duration::from_millis(5_000),
            grace: Duration::from_millis(1_000),
            automatic_spread: Duration::from_millis(30 * 60 * 1_000),
            keep_ready: Duration::from_secs(12 * 60 * 60),
        }
    }
}

/// The options of the service.
#[derive(Debug, Clone)]
pub struct Options {
    pub current_version: String,
    /// `process.platform` names: `darwin`, `win32`, `linux`.
    pub platform: &'static str,
    /// The text of the `unsupported` phase when this build cannot update (`error.update.unsupported`, or
    /// `managedByNix` for a Nix store install).
    pub unsupported_message: &'static str,
    /// `codebot-update-preference-v1.json` in the data folder.
    pub preference_file: PathBuf,
    /// `<data>/logs/update` (`update.log`).
    pub log_directory: Option<PathBuf>,
    /// `<data>/update-install.json` (macOS).
    pub install_record: Option<PathBuf>,
    /// `<data>/routine-hold.json`.
    pub routine_hold_file: Option<PathBuf>,
    /// The `.app` folder of a packaged macOS app.
    pub app_bundle: Option<PathBuf>,
    /// `$APPIMAGE` of a Linux AppImage.
    pub app_image: Option<PathBuf>,
    /// `process.getuid()`.
    pub current_uid: Option<u32>,
    pub timing: Timing,
}

/// `UPDATE_PREFERENCE_FILE` of `update-preference-store.ts` (in the data folder).
pub const PREFERENCE_FILE: &str = "codebot-update-preference-v1.json";
/// `UPDATE_INSTALL_RECORD_FILE` of `update-install-guard.ts`.
pub const INSTALL_RECORD_FILE: &str = "update-install.json";
/// `ROUTINE_HOLD_FILE` of `routine-hold-file.ts`.
pub const ROUTINE_HOLD_FILE: &str = "routine-hold.json";
const MAX_LOG_BYTES: u64 = 1024 * 1024;
const MAX_DIAGNOSTIC_EVENTS: usize = 20;
const INSTALL_TOOK_TOO_LONG: &str = "The install did not start in its time.";
const WAIT_LOG_INTERVAL: Duration = Duration::from_secs(10 * 60);
const OLD_INSTALLER_AGE: Duration = Duration::from_secs(60 * 60);

type CheckResult = Result<Option<String>, BackendError>;

/// `RequestedUpdate`'s schedule (the automatic install; a member's request when `member_id` is set, SRV2).
#[derive(Debug, Clone)]
struct Schedule {
    id: u64,
    member_id: Option<String>,
    requested_by: Option<String>,
    mode: RestartMode,
    waiting_for: Vec<String>,
    waiting_since: Option<Instant>,
    wait_logged_at: Option<Instant>,
}

impl Schedule {
    /// `describe(schedule)`.
    fn describe(&self) -> String {
        match &self.member_id {
            None => "the automatic install".into(),
            Some(id) => format!("member {id}"),
        }
    }
}

#[derive(Default)]
struct Requested {
    allowed: bool,
    auto_install: bool,
    schedule: Option<Schedule>,
    timer: u64,
    spread_timer: u64,
    spread_version: Option<String>,
    declined_version: Option<String>,
    installing: bool,
}

#[derive(Default)]
struct Idle {
    status: Option<IdleRestart>,
    held_since: Option<SystemTime>,
    timer: u64,
    restarting: bool,
    handed_off: bool,
}

struct State {
    status: Status,
    feed_configured: bool,
    auto_download: bool,
    downloaded_version: Option<String>,
    ready_since: Option<tokio::time::Instant>,
    not_installed_version: Option<String>,
    started: bool,
    checks_scheduled: bool,
    timers: u64,
    check_timer: u64,
    phase_timer: u64,
    check_generation: u64,
    download_generation: u64,
    install_generation: u64,
    active_download: Option<u64>,
    check_request: Option<watch::Receiver<Option<CheckResult>>>,
    download_in_flight: bool,
    download_cancel: Option<Arc<Notify>>,
    install_started: bool,
    pending_install_requests: u32,
    teardown_committed: bool,
    history: Vec<Value>,
    requested: Requested,
    idle: Idle,
}

impl State {
    fn next_timer(&mut self) -> u64 {
        self.timers += 1;
        self.timers
    }

    /// `#canDownload`.
    fn can_download(&self) -> bool {
        match self.status.phase {
            Phase::Available => true,
            // A failed install downloads again: the downloaded files can be gone (Retry).
            Phase::Error => {
                matches!(self.status.error_code, Some(FailureCode::DownloadFailed | FailureCode::InstallFailed))
                    && self.status.available_version.is_some()
            }
            _ => false,
        }
    }

    /// `#canInstall`.
    fn can_install(&self) -> bool {
        self.downloaded_version.is_some() && self.status.phase == Phase::Ready
    }

    /// `RequestedUpdate.#restarting`.
    fn requested_restarting(&self) -> bool {
        self.requested.installing || self.status.phase == Phase::Installing
    }

    /// `RequestedUpdate.#installsByItself`.
    fn installs_by_itself(&self) -> bool {
        self.requested.auto_install || self.status.required_version.is_some()
    }

    fn cancel_download(&mut self) {
        if let Some(cancel) = self.download_cancel.take() {
            cancel.notify_one();
        }
    }
}

/// The update service, the restart when idle and the scheduled restart of one app.
pub struct Updates<B: Backend> {
    inner: Arc<Inner<B>>,
}

impl<B: Backend> Clone for Updates<B> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

struct Inner<B> {
    backend: Option<B>,
    host: Arc<dyn Host>,
    options: Options,
    state: Mutex<State>,
    log_lock: Mutex<()>,
    preference_lock: Mutex<()>,
}

/// Runs background work on the current runtime (the app's, or a test's).
fn spawn(work: impl Future<Output = ()> + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn(work);
        }
        Err(_) => {
            tauri::async_runtime::spawn(work);
        }
    }
}

impl<B: Backend> Updates<B> {
    /// `backend` is `None` when this build cannot update (feature off, no key): the status is `unsupported`.
    /// `preference` is the saved preference; the feed is set by [`Updates::start`].
    pub fn new(backend: Option<B>, host: Arc<dyn Host>, preference: Preference, options: Options) -> Self {
        let not_installed_version =
            options.install_record.as_deref().and_then(|path| read_not_installed(path, &options.current_version));
        if let Some(version) = &not_installed_version {
            tracing::warn!("The last update restart did not install CodeBot {version}.");
        }
        let message = if backend.is_some() { text::NO_SERVER } else { options.unsupported_message };
        let status = Status {
            phase: Phase::Unsupported,
            current_version: options.current_version.clone(),
            available_version: None,
            progress: None,
            checked_at: None,
            message: Some(message.to_owned()),
            error_code: None,
            scheduled_restart: None,
            idle_restart: None,
            required_version: None,
        };
        let state = State {
            status,
            feed_configured: false,
            auto_download: preference.auto_download,
            downloaded_version: None,
            ready_since: None,
            not_installed_version,
            started: false,
            checks_scheduled: false,
            timers: 0,
            check_timer: 0,
            phase_timer: 0,
            check_generation: 0,
            download_generation: 0,
            install_generation: 0,
            active_download: None,
            check_request: None,
            download_in_flight: false,
            download_cancel: None,
            install_started: false,
            pending_install_requests: 0,
            teardown_committed: false,
            history: Vec::new(),
            requested: Requested {
                allowed: preference.allow_remote_updates,
                auto_install: preference.auto_install,
                ..Requested::default()
            },
            idle: Idle::default(),
        };
        let inner = Arc::new(Inner {
            backend,
            host,
            options,
            state: Mutex::new(state),
            log_lock: Mutex::new(()),
            preference_lock: Mutex::new(()),
        });
        let event = inner.record(&mut inner.lock());
        inner.append_log(&event);
        Self { inner }
    }

    /// `updater.start()` with the feed of `updateFeed.connect`: the first check after 12 s, then every hour.
    pub fn start(&self, feed_configured: bool) {
        let inner = &self.inner;
        let mut state = inner.lock();
        if state.started {
            return;
        }
        state.started = true;
        state.feed_configured = feed_configured;
        let (phase, message) = inner.resting(&state);
        state.status.phase = phase;
        state.status.message = message;
        state.checks_scheduled = true;
        if inner.active(&state) {
            inner.schedule_check(&mut state, inner.options.timing.initial_check);
        }
    }

    /// `stop()` of the update service and `dispose()` of the restart when idle (the quit): no more checks; a held
    /// routine window is saved.
    pub fn stop(&self) {
        let inner = &self.inner;
        let mut state = inner.lock();
        state.check_timer = 0;
        if state.status.phase != Phase::Installing {
            state.phase_timer = 0;
        }
        state.idle.timer = 0;
        state.requested.timer = 0;
        state.requested.spread_timer = 0;
        let held = state.idle.held_since;
        drop(state);
        inner.keep_hold(held);
    }

    /// `getStatus()`.
    pub fn status(&self) -> Status {
        self.inner.status()
    }

    /// `getDiagnostics()`: the last phases (`at`, `phase`, `errorCode`), oldest first.
    pub fn diagnostics(&self) -> Vec<Value> {
        self.inner.lock().history.clone()
    }

    /// `setFeed(configured)`: a new update server.
    pub fn set_feed(&self, configured: bool) {
        self.inner.set_feed(configured);
    }

    /// `setRequiredVersion(version)` and `requestedUpdate.setRequired(…)`: the minimum version that this app is below.
    pub fn set_required_version(&self, version: Option<String>) {
        self.inner.set_required_version(version);
    }

    /// `checkForUpdates()`.
    pub async fn check(&self) -> Status {
        self.inner.check(true).await
    }

    /// `downloadUpdate()`.
    pub async fn download(&self) -> Status {
        self.inner.download().await
    }

    /// The `update:install` handler: with work that a restart would stop (other than the agent start), the restart
    /// waits until no work runs (`idleRestart.request("update")`); else `installUpdate()`.
    pub async fn install(&self) -> Result<Status, String> {
        let readiness = self.inner.readiness().await;
        if readiness.reasons.iter().any(|reason| reason != "initialization") {
            return self.inner.idle_request(IdleTarget::Update);
        }
        self.inner.install().await?;
        Ok(self.status())
    }

    /// The work that a restart now would stop (agent work, remote desktop, file transfers, ...), without the agent
    /// start. Empty: a restart is safe.
    pub async fn restart_blockers(&self) -> Vec<String> {
        let readiness = self.inner.readiness().await;
        unique(readiness.reasons.into_iter().filter(|reason| reason != "initialization").collect())
    }

    /// `readUpdatePreference(updatePreferenceFile)`.
    pub fn preference(&self) -> Result<Preference, String> {
        read_preference_file(&self.inner.options.preference_file)
    }

    /// `requestedUpdate.setPreference(change)`.
    pub fn set_preference(&self, change: PreferenceChange) -> Result<Preference, String> {
        self.inner.set_preference(change)
    }

    /// `requestedUpdate.changeSettings(change)` of the host's update channel: refused when remote updates are off,
    /// else the preference changes and every app window hears of it (`update:preference-event`).
    pub fn change_settings(&self, change: PreferenceChange) -> Result<Preference, String> {
        self.inner.assert_allowed()?;
        let preference = self.inner.set_preference(change)?;
        self.inner.host.preference_changed(&preference);
        Ok(preference)
    }

    /// `requestedUpdate.start(member, mode)` of the host's update channel: an owner or admin of this server asks this
    /// app to update. Refused when remote updates are off or this build cannot update; else the restart is scheduled
    /// for that member, and the update is checked or downloaded first when it is not ready yet.
    pub fn request_from_member(&self, member_id: String, requested_by: String, mode: RestartMode) -> Result<Status, String> {
        self.inner.member_start(member_id, requested_by, mode)?;
        Ok(self.status())
    }

    /// Refuses with `REMOTE_DISABLED` when "updates from server admins" is off (a remote restart uses it too).
    pub fn assert_remote_allowed(&self) -> Result<(), String> {
        if self.inner.lock().requested.allowed { Ok(()) } else { Err(text::REMOTE_DISABLED.into()) }
    }

    /// `requestedUpdate.check()`: refused as [`Updates::request_from_member`]; the check runs in the background.
    pub fn check_for_member(&self) -> Result<Status, String> {
        self.inner.assert_allowed()?;
        let inner = Arc::clone(&self.inner);
        spawn(async move {
            inner.check(true).await;
        });
        Ok(self.status())
    }

    /// The preference that the host's update snapshot shows (`autoDownload`, `autoInstall`, `remoteUpdates`).
    pub fn remote_settings(&self) -> (bool, bool, bool) {
        let state = self.inner.lock();
        (state.auto_download, state.requested.auto_install, state.requested.allowed)
    }

    /// `update:cancel-scheduled-restart`: `requestedUpdate.cancel()`, then the status.
    pub fn cancel_scheduled_restart(&self) -> Result<Status, String> {
        self.inner.requested_cancel()?;
        Ok(self.status())
    }

    /// `idleRestart.request(target)`.
    pub fn restart_when_idle(&self, target: IdleTarget) -> Result<Status, String> {
        self.inner.idle_request(target)
    }

    /// `idleRestart.cancel()`.
    pub fn cancel_idle_restart(&self) -> Result<Status, String> {
        self.inner.idle_cancel()
    }

    /// `idleRestart.restartNow()`.
    pub fn restart_now(&self) -> Result<Status, String> {
        self.inner.idle_restart_now()
    }

    /// Runs one `update:*` request channel; `args` are the renderer's arguments.
    pub async fn call(&self, channel: &str, args: &[Value]) -> Result<Value, String> {
        let first = args.first().unwrap_or(&Value::Null);
        let status = match channel {
            "update:get-status" => self.status(),
            "update:check" => self.check().await,
            "update:download" => self.download().await,
            "update:install" => self.install().await?,
            "update:get-preference" => return to_json(&self.preference()?),
            "update:set-preference" => {
                let change = parse_preference_change(first)?;
                return to_json(&self.set_preference(change)?);
            }
            "update:cancel-scheduled-restart" => self.cancel_scheduled_restart()?,
            "update:restart-when-idle" => self.restart_when_idle(parse_idle_target(first)?)?,
            "update:cancel-idle-restart" => self.cancel_idle_restart()?,
            "update:restart-now" => self.restart_now()?,
            other => return Err(format!("channel not handled by the updater: {other}")),
        };
        to_json(&status)
    }
}

fn to_json(value: &impl Serialize) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

impl<B: Backend> Inner<B> {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `#active`: this build can update and a feed is set.
    fn active(&self, state: &State) -> bool {
        self.backend.is_some() && state.feed_configured
    }

    /// `#restingState`.
    fn resting(&self, state: &State) -> (Phase, Option<String>) {
        if self.backend.is_none() {
            (Phase::Unsupported, Some(self.options.unsupported_message.to_owned()))
        } else if !state.feed_configured {
            (Phase::Unsupported, Some(text::NO_SERVER.to_owned()))
        } else {
            (Phase::Idle, None)
        }
    }

    fn status(&self) -> Status {
        self.lock().status.clone()
    }

    /// `#recordStatus`: the last 20 phases, and one line for `update.log`.
    fn record(&self, state: &mut State) -> Value {
        let event = json!({
            "at": now_iso(),
            "phase": state.status.phase,
            "errorCode": state.status.error_code,
        });
        if state.history.len() >= MAX_DIAGNOSTIC_EVENTS {
            state.history.remove(0);
        }
        state.history.push(event.clone());
        let mut line = event;
        line["currentVersion"] = json!(state.status.current_version);
        line["availableVersion"] = json!(state.status.available_version);
        line["autoInstall"] = json!(state.requested.auto_install);
        line
    }

    /// `appendUpdateLog`: `<logs>/update.log` (0600, folder 0700), moved to `update.log.1` at 1 MiB. Failures are
    /// ignored.
    fn append_log(&self, event: &Value) {
        let Some(directory) = &self.options.log_directory else { return };
        let _guard = self.log_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = append_update_log(directory, event);
    }

    /// `#setStatus`: the change, the record, the time limit of the phase, then the `status` event (the renderer and the
    /// scheduled restart hear of it).
    fn set_status(self: &Arc<Self>, change: impl FnOnce(&mut Status)) {
        let (status, event) = {
            let mut state = self.lock();
            change(&mut state.status);
            let event = self.record(&mut state);
            self.arm_phase_timer(&mut state);
            (state.status.clone(), event)
        };
        self.append_log(&event);
        self.host.status_changed(&status);
        self.advance();
    }

    /// `#setError`.
    fn set_error(self: &Arc<Self>, code: FailureCode, message: Option<&str>) {
        let message = message.unwrap_or_else(|| error_message(code)).to_owned();
        self.set_status(|status| {
            status.phase = Phase::Error;
            status.progress = None;
            status.checked_at = Some(now_iso());
            status.message = Some(message);
            status.error_code = Some(code);
        });
    }

    /// `#armPhaseTimer`: a busy phase that does not change in its time fails (`#failStalledPhase`).
    fn arm_phase_timer(self: &Arc<Self>, state: &mut State) {
        let timing = &self.options.timing;
        let timeout = match state.status.phase {
            Phase::Checking => timing.check_timeout,
            Phase::Downloading => timing.download_stall,
            Phase::Installing => timing.install_timeout,
            _ => {
                state.phase_timer = 0;
                return;
            }
        };
        let id = state.next_timer();
        state.phase_timer = id;
        let this = Arc::clone(self);
        spawn(async move {
            tokio::time::sleep(timeout).await;
            {
                let mut state = this.lock();
                if state.phase_timer != id {
                    return;
                }
                state.phase_timer = 0;
            }
            this.fail_stalled_phase();
        });
    }

    /// `#failStalledPhase`.
    fn fail_stalled_phase(self: &Arc<Self>) {
        let mut state = self.lock();
        match state.status.phase {
            Phase::Checking => {
                state.check_generation += 1;
                drop(state);
                self.set_error(FailureCode::CheckFailed, Some(text::CHECK_STALLED));
                let mut state = self.lock();
                self.schedule_check(&mut state, self.options.timing.check_interval);
            }
            Phase::Downloading => {
                state.download_generation += 1;
                state.active_download = None;
                state.cancel_download();
                drop(state);
                self.set_error(FailureCode::DownloadFailed, Some(text::DOWNLOAD_STALLED));
            }
            Phase::Installing => {
                state.install_generation += 1;
                drop(state);
                self.set_error(FailureCode::InstallFailed, Some(text::INSTALL_FAILED));
            }
            _ => {}
        }
    }

    /// `#scheduleCheck`: one timer; a new one replaces the old.
    fn schedule_check(self: &Arc<Self>, state: &mut State, delay: Duration) {
        let id = state.next_timer();
        state.check_timer = id;
        let this = Arc::clone(self);
        spawn(async move {
            tokio::time::sleep(delay).await;
            {
                let mut state = this.lock();
                if state.check_timer != id {
                    return;
                }
                state.check_timer = 0;
            }
            this.check(false).await;
        });
    }

    /// `setFeed(configured)`.
    fn set_feed(self: &Arc<Self>, configured: bool) {
        let pending = {
            let mut state = self.lock();
            if self.backend.is_none() || state.install_started {
                state.feed_configured = configured;
                return;
            }
            let pending = state.check_request.clone();
            state.feed_configured = configured;
            state.check_generation += 1;
            state.download_generation += 1;
            state.active_download = None;
            state.cancel_download();
            state.downloaded_version = None;
            state.check_timer = 0;
            pending
        };
        self.set_status(|status| {
            status.available_version = None;
            status.progress = None;
            status.error_code = None;
            if configured {
                status.phase = Phase::Idle;
                status.message = None;
            } else {
                status.phase = Phase::Unsupported;
                status.message = Some(text::NO_SERVER.to_owned());
            }
        });
        let mut state = self.lock();
        if !configured || !state.started || !state.checks_scheduled {
            return;
        }
        let Some(mut pending) = pending else {
            self.schedule_check(&mut state, Duration::ZERO);
            return;
        };
        drop(state);
        let this = Arc::clone(self);
        spawn(async move {
            while pending.borrow().is_none() {
                if pending.changed().await.is_err() {
                    break;
                }
            }
            let mut state = this.lock();
            if this.active(&state) && state.check_timer == 0 && state.status.phase == Phase::Idle {
                this.schedule_check(&mut state, Duration::ZERO);
            }
        });
    }

    /// `#check(joinOutstandingRequest)`.
    async fn check(self: &Arc<Self>, join: bool) -> Status {
        enum Start {
            Answer(Box<Status>),
            Superseding,
            Check(u64),
        }
        let start = {
            let mut state = self.lock();
            if !self.active(&state) || state.teardown_committed {
                Start::Answer(Box::new(state.status.clone()))
            } else if state.status.phase == Phase::Ready {
                Start::Superseding
            } else if state.status.phase.busy() {
                if state.status.phase == Phase::Downloading && !join {
                    self.schedule_check(&mut state, self.options.timing.check_interval);
                }
                Start::Answer(Box::new(state.status.clone()))
            } else if state.check_request.is_some() && !join {
                self.schedule_check(&mut state, self.options.timing.check_interval);
                Start::Answer(Box::new(state.status.clone()))
            } else {
                state.check_generation += 1;
                Start::Check(state.check_generation)
            }
        };
        let generation = match start {
            Start::Answer(status) => return *status,
            Start::Superseding => return self.check_superseding(join).await,
            Start::Check(generation) => generation,
        };
        self.set_status(|status| {
            status.phase = Phase::Checking;
            status.progress = None;
            status.message = None;
            status.error_code = None;
        });
        let checked = self.issue_check().await;
        {
            let mut state = self.lock();
            if state.check_generation != generation {
                return state.status.clone();
            }
            self.schedule_check(&mut state, self.options.timing.check_interval);
        }
        match checked {
            Err(error) => self.set_error(FailureCode::CheckFailed, Some(describe_check_failure(&error))),
            Ok(Some(version)) => {
                {
                    let mut state = self.lock();
                    if state.downloaded_version.as_deref() != Some(version.as_str()) {
                        state.downloaded_version = None;
                    }
                }
                self.mark_available(version);
            }
            Ok(None) => {
                self.lock().downloaded_version = None;
                self.set_status(|status| {
                    status.phase = Phase::UpToDate;
                    status.available_version = None;
                    status.progress = None;
                    status.message = None;
                    status.error_code = None;
                    status.checked_at = Some(now_iso());
                });
            }
        }
        self.download_when_automatic();
        self.status()
    }

    /// `if (this.#autoDownload && this.#status.phase === "available") fork(downloadUpdate())`.
    fn download_when_automatic(self: &Arc<Self>) {
        let start = {
            let state = self.lock();
            state.auto_download && state.status.phase == Phase::Available
        };
        if start {
            self.fork_download();
        }
    }

    fn fork_download(self: &Arc<Self>) {
        let this = Arc::clone(self);
        spawn(async move {
            this.download().await;
        });
    }

    /// `#checkSupersedingRelease`: a check while an update is ready downloads a newer release in its place.
    async fn check_superseding(self: &Arc<Self>, asked: bool) -> Status {
        let downloaded = {
            let mut state = self.lock();
            self.schedule_check(&mut state, self.options.timing.check_interval);
            let keeps = !asked
                && state.status.required_version.is_none()
                && state.ready_since.is_some_and(|since| since.elapsed() < self.options.timing.keep_ready);
            if keeps || !state.auto_download || state.check_request.is_some() {
                return state.status.clone();
            }
            state.downloaded_version.clone()
        };
        let Ok(found) = self.issue_check().await else { return self.status() };
        let version = {
            let mut state = self.lock();
            let newer = match (&found, &downloaded) {
                (Some(found), Some(downloaded)) => crate::features::start_attempts::is_newer_release(found, downloaded),
                _ => false,
            };
            if state.status.phase != Phase::Ready
                || state.downloaded_version != downloaded
                || state.install_started
                || state.pending_install_requests > 0
                || state.teardown_committed
                || !state.auto_download
                || !newer
            {
                return state.status.clone();
            }
            state.downloaded_version = None;
            found.unwrap_or_default()
        };
        self.mark_available(version);
        self.fork_download();
        self.status()
    }

    /// `#issueCheck`: one request to the feed at a time; a second caller waits for the same answer.
    async fn issue_check(self: &Arc<Self>) -> CheckResult {
        type Pending = watch::Receiver<Option<CheckResult>>;
        enum Turn {
            Wait(Pending),
            Ask(watch::Sender<Option<CheckResult>>, Pending),
        }
        let turn = {
            let mut state = self.lock();
            match &state.check_request {
                Some(pending) => Turn::Wait(pending.clone()),
                None => {
                    let (sender, receiver) = watch::channel(None);
                    state.check_request = Some(receiver.clone());
                    Turn::Ask(sender, receiver)
                }
            }
        };
        match turn {
            Turn::Wait(mut pending) => loop {
                if let Some(result) = pending.borrow().clone() {
                    return result;
                }
                if pending.changed().await.is_err() {
                    return Err("The update check stopped.".into());
                }
            },
            Turn::Ask(sender, receiver) => {
                let result = match &self.backend {
                    Some(backend) => backend.check().await,
                    None => Err(text::UNSUPPORTED.into()),
                };
                if let Err(error) = &result {
                    log_failure("CodeBot update check failed.", error);
                }
                let _ = sender.send(Some(result.clone()));
                let mut state = self.lock();
                if state.check_request.as_ref().is_some_and(|pending| pending.same_channel(&receiver)) {
                    state.check_request = None;
                }
                result
            }
        }
    }

    /// `#markAvailable`.
    fn mark_available(self: &Arc<Self>, version: String) {
        self.set_status(|status| {
            status.phase = Phase::Available;
            status.available_version = Some(version);
            status.progress = None;
            status.message = None;
            status.error_code = None;
            status.checked_at = Some(now_iso());
        });
    }

    /// `#markReady`.
    fn mark_ready(self: &Arc<Self>, version: Option<String>) {
        let message = {
            let mut state = self.lock();
            state.downloaded_version = version.clone();
            state.ready_since = Some(tokio::time::Instant::now());
            version
                .as_ref()
                .filter(|version| state.not_installed_version.as_ref() == Some(*version))
                .map(|_| text::NOT_INSTALLED.to_owned())
        };
        self.set_status(|status| {
            status.phase = Phase::Ready;
            status.available_version = version;
            status.progress = Some(100);
            status.message = message;
            status.error_code = None;
        });
    }

    fn download_live(&self, generation: u64) -> bool {
        let state = self.lock();
        state.active_download == Some(generation) && state.download_generation == generation
    }

    /// `downloadUpdate()`.
    async fn download(self: &Arc<Self>) -> Status {
        let (generation, cancel) = {
            let mut state = self.lock();
            if !self.active(&state) || state.teardown_committed || !state.can_download() || state.download_in_flight
            {
                return state.status.clone();
            }
            state.download_in_flight = true;
            state.download_generation += 1;
            let generation = state.download_generation;
            state.active_download = Some(generation);
            let cancel = Arc::new(Notify::new());
            state.download_cancel = Some(Arc::clone(&cancel));
            (generation, cancel)
        };
        self.set_status(|status| {
            status.phase = Phase::Downloading;
            status.progress = None;
            status.message = None;
            status.error_code = None;
        });
        let report = |percent: f64| {
            // The plugin reports every network chunk (thousands in a download); one event for each whole percent
            // keeps the renderer's progress and the window events at the rate electron-updater gives.
            if self.download_live(generation) && self.status().progress != clamp_progress(percent) {
                self.set_status(|status| {
                    status.phase = Phase::Downloading;
                    status.progress = clamp_progress(percent);
                    status.error_code = None;
                });
            }
        };
        let result = match &self.backend {
            Some(backend) => tokio::select! {
                result = backend.download(&report) => result,
                () = cancel.notified() => Err(BackendError::from("The update download was stopped.")),
            },
            None => Err(text::UNSUPPORTED.into()),
        };
        match result {
            Ok(()) => {
                if self.download_live(generation) {
                    let version = {
                        let mut state = self.lock();
                        state.active_download = None;
                        state.status.available_version.clone()
                    };
                    self.mark_ready(version);
                }
            }
            Err(error) => {
                let current = self.lock().download_generation == generation;
                if current {
                    log_failure("CodeBot update download failed.", &error);
                    self.lock().active_download = None;
                    self.set_error(FailureCode::DownloadFailed, download_failure_message(&error));
                }
            }
        }
        {
            let mut state = self.lock();
            state.download_in_flight = false;
            if state.download_cancel.as_ref().is_some_and(|current| Arc::ptr_eq(current, &cancel)) {
                state.download_cancel = None;
            }
        }
        self.status()
    }

    /// `installUpdate()`: the refusals, then `installing`, `beforeInstall`, the install record and `quitAndInstall`.
    async fn install(self: &Arc<Self>) -> Result<(), String> {
        {
            let mut state = self.lock();
            if !state.can_install() || state.install_started {
                return Err(text::NOT_READY.into());
            }
            state.pending_install_requests += 1;
        }
        let siblings = self.host.siblings().await;
        self.lock().pending_install_requests -= 1;
        let siblings = siblings?;
        if !siblings.is_empty() {
            return Err(sibling_message(&siblings, self.options.current_uid).into());
        }
        if let Some(problem) = install_location_problem(
            self.options.platform,
            self.options.app_bundle.as_deref(),
            self.options.app_image.as_deref(),
        ) {
            tracing::warn!("{}", problem.log_line());
            return Err(problem.message().into());
        }
        let generation = {
            let mut state = self.lock();
            if !state.can_install() || state.install_started {
                return Err(text::NOT_READY.into());
            }
            state.install_generation += 1;
            state.install_started = true;
            state.install_generation
        };
        self.set_status(|status| {
            status.phase = Phase::Installing;
            status.progress = Some(100);
            status.message = None;
            status.error_code = None;
        });
        let Err(error) = self.hand_over(generation).await else { return Ok(()) };
        log_failure("CodeBot update install failed.", &error);
        self.host.install_failed();
        let still_waited_for = {
            let mut state = self.lock();
            state.teardown_committed = false;
            state.install_started = false;
            state.downloaded_version = None;
            if state.checks_scheduled {
                self.schedule_check(&mut state, self.options.timing.check_interval);
            }
            state.install_generation == generation
        };
        if !still_waited_for {
            return Ok(());
        }
        self.set_error(FailureCode::InstallFailed, Some(text::INSTALL_FAILED));
        Err(text::RESTART_FAILED.into())
    }

    async fn hand_over(self: &Arc<Self>, generation: u64) -> Result<(), BackendError> {
        self.lock().teardown_committed = true;
        self.host.before_install().await.map_err(BackendError::from)?;
        let pending = {
            let state = self.lock();
            if state.install_generation != generation {
                return Err(INSTALL_TOOK_TOO_LONG.into());
            }
            state.check_request.clone()
        };
        if let Some(mut pending) = pending {
            while pending.borrow().is_none() {
                if pending.changed().await.is_err() {
                    break;
                }
            }
        }
        let downloaded = {
            let state = self.lock();
            if state.install_generation != generation {
                return Err(INSTALL_TOOK_TOO_LONG.into());
            }
            state.downloaded_version.clone()
        };
        if self.options.platform == "darwin"
            && let (Some(path), Some(target)) = (&self.options.install_record, downloaded)
            && let Err(error) = write_install_record(path, &self.options.current_version, &target)
        {
            tracing::warn!(%error, "The update install record was not saved.");
        }
        let Some(backend) = &self.backend else { return Err(text::UNSUPPORTED.into()) };
        backend.install().await?;
        let mut state = self.lock();
        self.arm_phase_timer(&mut state);
        Ok(())
    }

    /// The restart readiness of now (`describeRestartReadiness`).
    async fn readiness(self: &Arc<Self>) -> Readiness {
        let mut input = self.host.readiness().await;
        input.updater_busy = self.lock().status.phase.busy();
        check_restart_readiness(input)
    }

    // The scheduled restart (`requested-update.ts`, local part).

    /// `#onStatus` / `#advance`: what the schedule does on each new status.
    fn advance(self: &Arc<Self>) {
        let mut state = self.lock();
        if state.requested.schedule.is_none() {
            drop(state);
            self.install_automatically();
            return;
        }
        match state.status.phase {
            Phase::Available => {
                drop(state);
                self.fork_download();
            }
            Phase::Ready => {
                if state.requested.timer == 0 {
                    self.schedule_attempt(&mut state, self.options.timing.grace);
                }
            }
            Phase::UpToDate | Phase::Error | Phase::Unsupported => {
                drop(state);
                self.clear_schedule();
            }
            _ => {}
        }
    }

    /// `setRequiredVersion` of the update service, then `#applyRequired` of the scheduled restart: a required update is
    /// looked for at once, downloaded, and installed when no work runs.
    fn set_required_version(self: &Arc<Self>, version: Option<String>) {
        let (status, clear) = {
            let mut state = self.lock();
            if state.status.required_version == version {
                return;
            }
            state.status.required_version = version;
            let automatic = state.requested.schedule.as_ref().is_some_and(|schedule| schedule.member_id.is_none());
            (state.status.clone(), automatic && !state.installs_by_itself() && !state.requested_restarting())
        };
        self.host.status_changed(&status);
        if clear {
            self.clear_schedule();
            return;
        }
        let unknown = matches!(status.phase, Phase::Idle | Phase::UpToDate)
            || (status.phase == Phase::Error && status.error_code == Some(FailureCode::CheckFailed));
        if status.required_version.is_none() || !unknown {
            self.advance();
            return;
        }
        let this = Arc::clone(self);
        spawn(async move {
            this.check(true).await;
        });
    }

    /// `#installAutomatically`: with `autoInstall`, a found update is downloaded and installed when no work runs, at
    /// a random time within 30 minutes (so the computers of a team do not restart at once). A required update does not
    /// wait for that time.
    fn install_automatically(self: &Arc<Self>) {
        let mut state = self.lock();
        if !state.installs_by_itself() {
            return;
        }
        let Some(available) = state.status.available_version.clone() else { return };
        if state.requested.declined_version.as_ref() == Some(&available) {
            return;
        }
        match state.status.phase {
            Phase::Available => {
                drop(state);
                self.fork_download();
            }
            Phase::Ready => {
                if state.status.required_version.is_some() {
                    state.requested.spread_timer = 0;
                } else if state.requested.spread_timer != 0 {
                    return;
                } else if state.requested.spread_version.as_ref() != Some(&available) {
                    state.requested.spread_version = Some(available.clone());
                    let spread = self.options.timing.automatic_spread.as_millis() as f64;
                    let wait = (self.host.random() * spread).floor();
                    if wait > 0.0 {
                        tracing::info!(
                            "The automatic restart into {available} waits {} s.",
                            (wait / 1000.0).round() as u64
                        );
                        let id = state.next_timer();
                        state.requested.spread_timer = id;
                        let this = Arc::clone(self);
                        spawn(async move {
                            tokio::time::sleep(Duration::from_millis(wait as u64)).await;
                            {
                                let mut state = this.lock();
                                if state.requested.spread_timer != id {
                                    return;
                                }
                                state.requested.spread_timer = 0;
                            }
                            this.advance();
                        });
                        return;
                    }
                }
                let id = state.next_timer();
                state.requested.schedule = Some(Schedule {
                    id,
                    member_id: None,
                    requested_by: None,
                    mode: RestartMode::WhenIdle,
                    waiting_for: Vec::new(),
                    waiting_since: None,
                    wait_logged_at: None,
                });
                tracing::info!("Scheduled the automatic restart into {available}.");
                drop(state);
                self.publish_schedule();
                let mut state = self.lock();
                self.schedule_attempt(&mut state, self.options.timing.grace);
            }
            _ => {}
        }
    }

    /// `#scheduleAttempt`.
    fn schedule_attempt(self: &Arc<Self>, state: &mut State, delay: Duration) {
        let id = state.next_timer();
        state.requested.timer = id;
        let this = Arc::clone(self);
        spawn(async move {
            tokio::time::sleep(delay).await;
            {
                let mut state = this.lock();
                if state.requested.timer != id {
                    return;
                }
                state.requested.timer = 0;
            }
            this.attempt().await;
        });
    }

    /// `#attemptEffect`: waits while work runs (`when-idle`), then installs.
    async fn attempt(self: &Arc<Self>) {
        let mode = {
            let state = self.lock();
            let Some(schedule) = &state.requested.schedule else { return };
            if state.status.phase != Phase::Ready {
                return;
            }
            schedule.mode
        };
        let waiting_for = if mode == RestartMode::WhenIdle { self.waiting_for().await } else { Vec::new() };
        enum Next {
            Stop,
            Wait { publish: bool },
            Install { id: u64, automatic: bool, available: Option<String>, republish: bool },
        }
        let next = {
            let mut state = self.lock();
            let available = state.status.available_version.clone();
            match state.requested.schedule.as_mut() {
                None => Next::Stop,
                Some(schedule) if !waiting_for.is_empty() => {
                    schedule.waiting_since.get_or_insert_with(Instant::now);
                    let publish = waiting_for != schedule.waiting_for;
                    if publish {
                        schedule.waiting_for = waiting_for.clone();
                    }
                    if publish && schedule.wait_logged_at.is_none_or(|at| at.elapsed() >= WAIT_LOG_INTERVAL) {
                        schedule.wait_logged_at = Some(Instant::now());
                        tracing::info!(
                            "The update restart that {} asked for waits for: {}.",
                            schedule.describe(),
                            waiting_for.join(", ")
                        );
                    }
                    Next::Wait { publish }
                }
                Some(schedule) => {
                    if let Some(since) = schedule.waiting_since {
                        tracing::info!(
                            "The update restart that {} asked for stopped waiting after {} s.",
                            schedule.describe(),
                            since.elapsed().as_secs_f64().round() as u64
                        );
                    }
                    let republish = !schedule.waiting_for.is_empty();
                    schedule.waiting_for.clear();
                    tracing::info!("Restarting to install the update that {} asked for.", schedule.describe());
                    let next =
                        Next::Install { id: schedule.id, automatic: schedule.member_id.is_none(), available, republish };
                    state.requested.installing = true;
                    next
                }
            }
        };
        let (id, automatic, available) = match next {
            Next::Stop => return,
            Next::Wait { publish } => {
                if publish {
                    self.publish_schedule();
                }
                let mut state = self.lock();
                self.schedule_attempt(&mut state, self.options.timing.poll);
                return;
            }
            Next::Install { id, automatic, available, republish } => {
                if republish {
                    self.publish_schedule();
                }
                (id, automatic, available)
            }
        };
        let installed = self.install().await;
        let mut state = self.lock();
        state.requested.installing = false;
        if let Err(error) = installed {
            tracing::info!("The requested update restart failed: {error}");
            if state.requested.schedule.as_ref().is_some_and(|schedule| schedule.id == id) {
                if automatic {
                    state.requested.declined_version = available;
                }
                drop(state);
                self.clear_schedule();
            }
        }
    }

    /// `#waitingFor` (no client use in the desktop app).
    async fn waiting_for(self: &Arc<Self>) -> Vec<String> {
        let readiness = self.readiness().await;
        if readiness.safe_to_restart { Vec::new() } else { unique(readiness.reasons) }
    }

    /// `#clear`.
    fn clear_schedule(self: &Arc<Self>) {
        {
            let mut state = self.lock();
            state.requested.timer = 0;
            state.requested.schedule = None;
        }
        self.publish_schedule();
    }

    /// `#publish`: `setScheduledRestart` (the `status` event without a new `#advance`).
    fn publish_schedule(self: &Arc<Self>) {
        let status = {
            let mut state = self.lock();
            state.status.scheduled_restart = state.requested.schedule.as_ref().map(|schedule| ScheduledRestart {
                requested_by: schedule.requested_by.clone(),
                mode: schedule.mode,
                waiting_for: schedule.waiting_for.clone(),
            });
            state.status.clone()
        };
        self.host.status_changed(&status);
    }

    /// `setPreference(change)`: the file, then the automatic download and install and the schedule follow it.
    fn set_preference(self: &Arc<Self>, change: PreferenceChange) -> Result<Preference, String> {
        let preference = {
            let _guard = self.preference_lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut preference = read_preference_file(&self.options.preference_file)?;
            change.apply(&mut preference);
            write_preference(&self.options.preference_file, &preference).map_err(|error| error.to_string())?;
            preference
        };
        // `setAutoDownload`.
        let download = {
            let mut state = self.lock();
            state.auto_download = preference.auto_download;
            preference.auto_download && self.active(&state) && state.status.phase == Phase::Available
        };
        if download {
            self.fork_download();
        }
        let clear = {
            let mut state = self.lock();
            state.requested.allowed = preference.allow_remote_updates;
            state.requested.auto_install = preference.auto_install;
            match &state.requested.schedule {
                Some(schedule) if !state.requested_restarting() => {
                    if schedule.member_id.is_none() { !state.installs_by_itself() } else { !state.requested.allowed }
                }
                _ => false,
            }
        };
        if clear {
            self.clear_schedule();
        }
        self.advance();
        Ok(preference)
    }

    /// `start(member, mode)` of `requested-update.ts`.
    fn member_start(self: &Arc<Self>, member_id: String, requested_by: String, mode: RestartMode) -> Result<(), String> {
        self.assert_allowed()?;
        {
            let mut state = self.lock();
            if state.requested_restarting() || state.idle.restarting {
                return Err(text::RESTART_STARTED.into());
            }
            state.requested.declined_version = None;
            state.requested.timer = 0;
            let id = state.next_timer();
            tracing::info!("Member {member_id} asked for an update restart ({}).", if mode == RestartMode::Now { "now" } else { "when-idle" });
            state.requested.schedule = Some(Schedule {
                id,
                member_id: Some(member_id),
                requested_by: Some(requested_by),
                mode,
                waiting_for: Vec::new(),
                waiting_since: None,
                wait_logged_at: None,
            });
        }
        self.publish_schedule();
        let mut state = self.lock();
        if state.status.phase == Phase::Ready {
            self.schedule_attempt(&mut state, self.options.timing.grace);
        } else if state.can_download() {
            drop(state);
            self.fork_download();
        } else if !matches!(state.status.phase, Phase::Checking | Phase::Downloading) {
            drop(state);
            let this = Arc::clone(self);
            spawn(async move {
                this.check(true).await;
            });
        }
        Ok(())
    }

    /// `#assertAllowed` (no host-managed updates in this app).
    fn assert_allowed(&self) -> Result<(), String> {
        let state = self.lock();
        if !state.requested.allowed {
            return Err(text::REMOTE_DISABLED.into());
        }
        if state.status.phase == Phase::Unsupported {
            return Err(text::UNSUPPORTED.into());
        }
        Ok(())
    }

    /// `requestedUpdate.cancel()`.
    fn requested_cancel(self: &Arc<Self>) -> Result<(), String> {
        let mut state = self.lock();
        if state.requested_restarting() {
            return Err(text::RESTART_STARTED.into());
        }
        let Some(schedule) = &state.requested.schedule else { return Ok(()) };
        tracing::info!("The update restart that {} asked for was cancelled.", schedule.describe());
        state.requested.declined_version = state.status.available_version.clone();
        drop(state);
        self.clear_schedule();
        Ok(())
    }

    // The restart when idle (`idle-restart.ts`).

    /// `request(target)`.
    fn idle_request(self: &Arc<Self>, target: IdleTarget) -> Result<Status, String> {
        let hold = {
            let mut state = self.lock();
            if state.idle.restarting || state.status.phase == Phase::Installing {
                return Err(text::ALREADY_RESTARTING.into());
            }
            if target == IdleTarget::Update && state.status.phase != Phase::Ready {
                return Err(text::NOT_READY.into());
            }
            let hold = state.idle.held_since.is_none();
            if hold {
                state.idle.held_since = Some(SystemTime::now());
            }
            hold
        };
        if hold {
            self.host.hold_routines();
        }
        tracing::info!("The user asked for a restart when idle ({}).", target.name());
        self.idle_publish(Some(IdleRestart { target, waiting_for: Vec::new(), error: None }));
        let mut state = self.lock();
        self.idle_schedule(&mut state, Duration::ZERO);
        Ok(state.status.clone())
    }

    /// `restartNow()`.
    fn idle_restart_now(self: &Arc<Self>) -> Result<Status, String> {
        let status = {
            let mut state = self.lock();
            if state.idle.restarting || state.status.phase == Phase::Installing {
                return Err(text::ALREADY_RESTARTING.into());
            }
            let Some(status) = state.idle.status.clone().filter(|status| status.error.is_none()) else {
                return Ok(state.status.clone());
            };
            state.idle.timer = 0;
            status
        };
        let waiting = if status.waiting_for.is_empty() { "nothing".to_owned() } else { status.waiting_for.join(", ") };
        tracing::info!("The user asked to restart now while waiting for: {waiting}.");
        self.idle_start_restart(&status);
        let this = Arc::clone(self);
        spawn(async move { this.idle_restart(status).await });
        Ok(self.status())
    }

    /// `cancel()`.
    fn idle_cancel(self: &Arc<Self>) -> Result<Status, String> {
        {
            let state = self.lock();
            if state.idle.restarting {
                return Err(text::ALREADY_RESTARTING.into());
            }
            if state.idle.status.as_ref().is_some_and(|status| status.error.is_none()) {
                tracing::info!("The restart when idle was cancelled.");
            }
        }
        self.idle_end(None);
        Ok(self.status())
    }

    fn idle_schedule(self: &Arc<Self>, state: &mut State, delay: Duration) {
        let id = state.next_timer();
        state.idle.timer = id;
        let this = Arc::clone(self);
        spawn(async move {
            tokio::time::sleep(delay).await;
            {
                let mut state = this.lock();
                if state.idle.timer != id {
                    return;
                }
                state.idle.timer = 0;
            }
            this.idle_attempt().await;
        });
    }

    /// `#attempt`.
    async fn idle_attempt(self: &Arc<Self>) {
        let Some(status) = self.lock().idle.status.clone().filter(|status| status.error.is_none()) else { return };
        let readiness = self.readiness().await;
        if self.lock().idle.status.as_ref() != Some(&status) {
            // Cancelled or ended while the readiness was read.
            return;
        }
        if !readiness.safe_to_restart {
            let waiting_for = unique(readiness.reasons);
            if waiting_for != status.waiting_for {
                self.idle_publish(Some(IdleRestart { waiting_for, ..status }));
            }
            let mut state = self.lock();
            self.idle_schedule(&mut state, self.options.timing.poll);
            return;
        }
        tracing::info!("No work runs.");
        self.idle_start_restart(&status);
        self.idle_restart(status).await;
    }

    /// `#startRestart`.
    fn idle_start_restart(self: &Arc<Self>, status: &IdleRestart) {
        let held = {
            let mut state = self.lock();
            state.idle.restarting = true;
            state.idle.held_since
        };
        self.idle_publish(Some(IdleRestart { waiting_for: Vec::new(), ..status.clone() }));
        self.keep_hold(held);
    }

    /// `#restart`.
    async fn idle_restart(self: &Arc<Self>, status: IdleRestart) {
        if status.target == IdleTarget::Relaunch {
            tracing::info!("Restarting CodeBot.");
            self.host.relaunch();
            return;
        }
        tracing::info!("Installing the update.");
        match self.install().await {
            Ok(()) => {
                {
                    let mut state = self.lock();
                    state.idle.restarting = false;
                    state.idle.handed_off = true;
                }
                self.idle_publish(None);
            }
            Err(message) => {
                tracing::info!("The restart when idle failed: {message}");
                {
                    let mut state = self.lock();
                    state.idle.restarting = false;
                    if state.status.error_code == Some(FailureCode::InstallFailed) {
                        state.idle.handed_off = true;
                    }
                }
                self.idle_end(Some(IdleRestart { waiting_for: Vec::new(), error: Some(message), ..status }));
            }
        }
    }

    /// `#end`.
    fn idle_end(self: &Arc<Self>, status: Option<IdleRestart>) {
        self.lock().idle.timer = 0;
        self.idle_publish(status);
        let release = {
            let mut state = self.lock();
            let release = state.idle.held_since.is_some() && !state.idle.handed_off;
            if release {
                state.idle.held_since = None;
            }
            release
        };
        if release {
            self.record_hold(None);
            self.host.release_routines();
        }
    }

    /// `#keepHold`: the routines stay held at the next start until this restart is over.
    fn keep_hold(&self, held_since: Option<SystemTime>) {
        if let Some(since) = held_since {
            self.record_hold(Some((since, SystemTime::now())));
        }
    }

    /// `recordHold`: `writeRoutineHold` or `clearRoutineHold`.
    fn record_hold(&self, window: Option<(SystemTime, SystemTime)>) {
        let Some(path) = &self.options.routine_hold_file else { return };
        let result = match window {
            Some((since, until)) => std::fs::write(
                path,
                json!({ "version": 1, "since": iso_from_time(since), "until": iso_from_time(until) }).to_string(),
            ),
            None => match std::fs::remove_file(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            },
        };
        if let Err(error) = result {
            tracing::warn!(%error, "The routine hold could not be saved.");
        }
    }

    /// `#publish` of the restart when idle: `setIdleRestart` (the `status` event).
    fn idle_publish(self: &Arc<Self>, idle: Option<IdleRestart>) {
        let status = {
            let mut state = self.lock();
            state.idle.status = idle.clone();
            state.status.idle_restart = idle;
            state.status.clone()
        };
        self.host.status_changed(&status);
        self.advance();
    }
}

/// `#logFailure`.
fn log_failure(text: &str, error: &BackendError) {
    tracing::warn!(code = ?error.code, status_code = ?error.status, message = %error.message, "{text}");
}

/// `#siblingSessionMessage`.
fn sibling_message(siblings: &[Sibling], current_uid: Option<u32>) -> &'static str {
    match current_uid {
        Some(uid) if siblings.iter().all(|sibling| sibling.uid == uid) => text::SIBLING_SESSION_SAME_ACCOUNT,
        _ => text::SIBLING_SESSION,
    }
}

/// Why an install cannot start from where the app is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationProblem {
    ReadOnlyVolume,
    AppImageMissing,
    AppImageReadOnly,
}

impl LocationProblem {
    fn message(self) -> &'static str {
        match self {
            Self::ReadOnlyVolume => text::READ_ONLY_LOCATION,
            Self::AppImageMissing => text::APP_IMAGE_MISSING,
            Self::AppImageReadOnly => text::APP_IMAGE_READ_ONLY,
        }
    }

    fn log_line(self) -> &'static str {
        match self {
            Self::ReadOnlyVolume => "CodeBot update install refused: the application runs from a read-only volume.",
            Self::AppImageMissing => "CodeBot update install refused: the AppImage file is missing.",
            Self::AppImageReadOnly => "CodeBot update install refused: the AppImage folder is not writable.",
        }
    }
}

/// `isOnReadOnlyVolume` (macOS bundle; App Translocation counts) and `findAppImageInstallProblem` (Linux).
pub fn install_location_problem(platform: &str, bundle: Option<&Path>, app_image: Option<&Path>) -> Option<LocationProblem> {
    if platform == "darwin"
        && let Some(bundle) = bundle
    {
        if bundle.to_string_lossy().contains("/AppTranslocation/") {
            return Some(LocationProblem::ReadOnlyVolume);
        }
        if let Err(error) = writable(bundle)
            && error.raw_os_error() == Some(EROFS)
        {
            return Some(LocationProblem::ReadOnlyVolume);
        }
    }
    if platform == "linux"
        && let Some(image) = app_image
    {
        if let Err(error) = std::fs::metadata(image)
            && (error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(ENOTDIR))
        {
            return Some(LocationProblem::AppImageMissing);
        }
        let folder = image.parent().unwrap_or(Path::new("."));
        if writable(folder).is_err() {
            return Some(LocationProblem::AppImageReadOnly);
        }
    }
    None
}

#[cfg(unix)]
const EROFS: i32 = libc::EROFS;
#[cfg(not(unix))]
const EROFS: i32 = 30;
#[cfg(unix)]
const ENOTDIR: i32 = libc::ENOTDIR;
#[cfg(not(unix))]
const ENOTDIR: i32 = 20;

/// `access(path, W_OK)`.
#[cfg(unix)]
#[allow(unsafe_code)]
fn writable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    // SAFETY: `name` is a valid C string for the call.
    if unsafe { libc::access(name.as_ptr(), libc::W_OK) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

#[cfg(not(unix))]
fn writable(path: &Path) -> std::io::Result<()> {
    let metadata = std::fs::metadata(path)?;
    if metadata.permissions().readonly() { Err(std::io::Error::other("read-only")) } else { Ok(()) }
}

/// `parseSiblingInstances`: the lines of `/bin/ps -axww -o pid=,ppid=,uid=,command=` that run this executable, without this
/// process and the processes that it started (`excludedPids`: the servers on this computer; also the voice hosts).
/// The restart watcher is not a copy of the app: it can be a child of an earlier run.
pub fn parse_siblings(output: &str, executable: &str, current_pid: u32) -> Vec<Sibling> {
    if executable.trim().is_empty() {
        return Vec::new();
    }
    let processes: Vec<(u32, u32, u32, &str)> = output
        .split('\n')
        .filter_map(|line| {
            let mut rest = line.trim();
            let mut number = || {
                let (digits, after) = rest.split_once(char::is_whitespace)?;
                rest = after.trim_start();
                digits.chars().all(|c| c.is_ascii_digit()).then(|| digits.parse::<u32>().ok())?
            };
            Some((number()?, number()?, number()?, rest))
        })
        .collect();
    let parents: HashMap<u32, u32> = processes.iter().map(|(pid, parent, ..)| (*pid, *parent)).collect();
    let watcher = format!("{executable} {} ", codebot_restart_guard::WATCHER_FLAG);
    let started_here = |pid: u32| {
        std::iter::successors(Some(pid), |pid| parents.get(pid).copied().filter(|parent| parent != pid))
            .take(parents.len())
            .any(|pid| pid == current_pid)
    };
    let waiting = format!("{executable} {}", codebot_restart_guard::BACKGROUND_ARGUMENT);
    let own_user = processes.iter().find(|(pid, ..)| *pid == current_pid).map(|(_, _, uid, _)| *uid);
    processes
        .iter()
        .filter(|(pid, _, uid, command)| {
            (*command == executable || command.starts_with(&format!("{executable} ")))
                && !command.starts_with(&watcher)
                && !(*command == waiting && Some(*uid) == own_user)
                && !started_here(*pid)
        })
        .map(|(pid, _, uid, _)| Sibling { pid: *pid, uid: *uid })
        .collect()
}

/// `readNotInstalledUpdate`: the version that the last install restart did not install, else the record goes.
pub fn read_not_installed(path: &Path, current_version: &str) -> Option<String> {
    let record = std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let from = record.as_ref().and_then(|record| record.get("fromVersion")).and_then(Value::as_str);
    let target = record.as_ref().and_then(|record| record.get("targetVersion")).and_then(Value::as_str);
    if let (Some(from), Some(target)) = (from, target)
        && from == current_version
        && target != current_version
    {
        return Some(target.to_owned());
    }
    let _ = std::fs::remove_file(path);
    None
}

/// `writeUpdateInstallRecord` (0600).
fn write_install_record(path: &Path, from: &str, target: &str) -> std::io::Result<()> {
    use std::io::Write;
    let text = json!({ "fromVersion": from, "targetVersion": target }).to_string();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

/// `appendUpdateLog`.
fn append_update_log(directory: &Path, event: &Value) -> std::io::Result<()> {
    use std::io::Write;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)?;
    let path = directory.join("update.log");
    let size = std::fs::metadata(&path).map(|metadata| metadata.len()).unwrap_or(0);
    if size >= MAX_LOG_BYTES {
        let rotated = directory.join("update.log.1");
        let _ = std::fs::remove_file(&rotated);
        std::fs::rename(&path, &rotated)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(format!("{event}\n").as_bytes())
}

/// `readUpdatePreference` for the channels: the default unless the file has `version: 1` and a boolean
/// `autoDownload` (a field that is not a boolean takes its default); a missing file or text that is not JSON gives the
/// defaults, other read errors fail.
pub fn read_preference_file(path: &Path) -> Result<Preference, String> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Preference::default()),
        Err(error) => return Err(error.to_string()),
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else { return Ok(Preference::default()) };
    Ok(preference_of(&value))
}

fn preference_of(value: &Value) -> Preference {
    let defaults = Preference::default();
    let (Some(1), Some(auto_download)) =
        (value.get("version").and_then(Value::as_u64), value.get("autoDownload").and_then(Value::as_bool))
    else {
        return defaults;
    };
    Preference {
        auto_download,
        allow_remote_updates: value
            .get("allowRemoteUpdates")
            .and_then(Value::as_bool)
            .unwrap_or(defaults.allow_remote_updates),
        auto_install: value.get("autoInstall").and_then(Value::as_bool).unwrap_or(defaults.auto_install),
    }
}

/// Reads the saved preference for the start: any failure gives the defaults (the same as a first start).
pub fn read_preference(path: &Path) -> Preference {
    read_preference_file(path).unwrap_or_default()
}

/// `writeUpdatePreference`: `{ version: 1, ...preference }` through a temporary file (`writePreferenceFile`).
pub fn write_preference(path: &Path, preference: &Preference) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut value = serde_json::to_value(preference).map_err(std::io::Error::other)?;
    if let Some(object) = value.as_object_mut() {
        object.insert("version".into(), Value::from(1));
    }
    crate::prefs::write_json_atomically(path, &value)
}

/// `isNixStoreInstall`.
pub fn unsupported_message(executable: &Path) -> &'static str {
    if executable.starts_with("/nix/store/") { text::MANAGED_BY_NIX } else { text::UNSUPPORTED }
}

/// The backend this build uses: `tauri-plugin-updater` with the feature `updater`, none without it.
#[cfg(feature = "updater")]
pub type ShellBackend = tauri_backend::TauriBackend<tauri::Wry>;

/// Without the feature there is no backend; this type is never made (`Updates::new` gets `None`).
#[cfg(not(feature = "updater"))]
pub enum ShellBackend {}

#[cfg(not(feature = "updater"))]
impl Backend for ShellBackend {
    async fn check(&self) -> Result<Option<String>, BackendError> {
        match *self {}
    }
    async fn download(&self, _progress: &(dyn Fn(f64) + Sync)) -> Result<(), BackendError> {
        match *self {}
    }
    async fn install(&self) -> Result<(), BackendError> {
        match *self {}
    }
}

/// Starts the updater when this build has it and a public key: `CODEBOT_UPDATER_PUBKEY` at run time (a test build only:
/// a release takes only updates with the key of its build), else the key of the build (`CODEBOT_UPDATER_PUBKEY` when it
/// was built, else `plugins.updater.pubkey` of the config, see `tauri.updater.conf.json`). It is on in a packaged app with a key of the build (as `electron-updater` in a packaged
/// app); `CODEBOT_TAURI_UPDATER` turns it on (`1`, `true`, `on`) or off (`0`, `false`, `off`). The feed is read at
/// each check (`features::update_feed`: the Settings URL, `CODEBOT_UPDATE_URL`, then the build's feed), plus
/// `tauri-latest.json`.
#[cfg(feature = "updater")]
pub fn shell_backend(app: &tauri::AppHandle) -> Option<ShellBackend> {
    let config_key = app
        .config()
        .plugins
        .0
        .get("updater")
        .and_then(|updater| updater.get("pubkey"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let built_in =
        option_env!("CODEBOT_UPDATER_PUBKEY").map(str::to_owned).or(config_key).filter(|key| !key.trim().is_empty());
    let own_key = if crate::shell::TEST_BUILD { std::env::var("CODEBOT_UPDATER_PUBKEY").ok() } else { None };
    let Some(pubkey) = own_key.filter(|key| !key.trim().is_empty()).or_else(|| built_in.clone()) else {
        tracing::warn!("The updater is off: this build has no update public key (plugins.updater.pubkey is empty).");
        return None;
    };
    let switch = std::env::var("CODEBOT_TAURI_UPDATER").ok();
    let packaged = crate::features::packaged();
    if !updater_switch(switch.as_deref(), packaged, built_in.is_some()) {
        tracing::warn!(
            packaged,
            switch = switch.as_deref().unwrap_or("unset"),
            "The updater is off: it runs only in a packaged app with a build key, or with CODEBOT_TAURI_UPDATER=1."
        );
        return None;
    }
    if let Err(error) = app.plugin(tauri_plugin_updater::Builder::new().pubkey(pubkey.clone()).build()) {
        tracing::error!(%error, "The updater is off: its plugin did not start (check plugins.updater in the config).");
        return None;
    }
    tracing::info!("The updater is on.");
    let feed = app.clone();
    Some(tauri_backend::TauriBackend::new(
        app.clone(),
        pubkey,
        Box::new(move || crate::features::update_endpoint(&feed)),
        Box::new(crate::features::lifecycle::relaunch_after_update),
    ))
}

/// `CODEBOT_TAURI_UPDATER` when it is a known switch value, else on only in a packaged app with a key of the build.
#[cfg_attr(not(feature = "updater"), allow(dead_code))]
pub fn updater_switch(value: Option<&str>, packaged: bool, built_in_key: bool) -> bool {
    match value.map(|value| value.trim().to_lowercase()).as_deref() {
        Some("1" | "true" | "on") => true,
        Some("0" | "false" | "off") => false,
        _ => packaged && built_in_key,
    }
}

#[cfg(not(feature = "updater"))]
pub fn shell_backend(_app: &tauri::AppHandle) -> Option<ShellBackend> {
    tracing::warn!("The updater is off: this build was made without the cargo feature `updater`.");
    None
}

#[cfg(feature = "updater")]
pub mod tauri_backend {
    use super::{Backend, BackendError};
    use crate::features::lifecycle::Installer;
    use tauri::Runtime;
    use tauri_plugin_updater::{Update, UpdaterExt};
    use tokio::sync::Mutex;

    /// The feed's manifest URL at each check (`features::update_endpoint`).
    pub type Endpoint = Box<dyn Fn() -> Option<url::Url> + Send + Sync>;
    /// The app starts again after the files are replaced (`quitAndInstall(false, true)`).
    pub type Restart<R> = Box<dyn Fn(&tauri::AppHandle<R>, Option<Installer>) + Send + Sync>;

    /// `tauri-plugin-updater`: checks the feed, downloads (the plugin checks the signature) and installs.
    pub struct TauriBackend<R: Runtime> {
        app: tauri::AppHandle<R>,
        pubkey: String,
        endpoint: Endpoint,
        restart: Restart<R>,
        found: Mutex<Option<Update>>,
        downloaded: Mutex<Option<(Update, Vec<u8>)>>,
    }

    impl<R: Runtime> TauriBackend<R> {
        pub fn new(app: tauri::AppHandle<R>, pubkey: String, endpoint: Endpoint, restart: Restart<R>) -> Self {
            Self { app, pubkey, endpoint, restart, found: Mutex::new(None), downloaded: Mutex::new(None) }
        }

        #[cfg(test)]
        pub async fn downloaded_version(&self) -> Option<String> {
            self.downloaded.lock().await.as_ref().map(|(update, _)| update.version.clone())
        }

        async fn ask(&self) -> Result<Option<Update>, BackendError> {
            let feed = (self.endpoint)().ok_or(crate::features::update_feed::NO_SERVER)?;
            let updater = self
                .app
                .updater_builder()
                .endpoints(vec![feed])
                .map_err(error)?
                .pubkey(self.pubkey.clone())
                .on_before_exit(|| {})
                .build()
                .map_err(error)?;
            match updater.check().await {
                // The release is out but the build for this system is not in the feed yet (the Mac release is published
                // at once; the Windows CI job adds its entry later): no update yet, not an error.
                Err(tauri_plugin_updater::Error::TargetNotFound(_) | tauri_plugin_updater::Error::TargetsNotFound(_)) => Ok(None),
                other => other.map_err(error),
            }
        }
    }

    /// electron-updater's codes for the plugin's failures, so `describeCheckFailure` and `downloadFailureMessage`
    /// choose the same texts.
    pub fn error(failure: tauri_plugin_updater::Error) -> BackendError {
        use tauri_plugin_updater::Error;
        let message = failure.to_string();
        let (code, status) = match &failure {
            Error::Reqwest(request) => {
                let code = if request.is_timeout() {
                    Some("ETIMEDOUT")
                } else if request.is_connect() {
                    Some("ECONNREFUSED")
                } else {
                    None
                };
                (code.map(str::to_owned), request.status().map(|status| status.as_u16()))
            }
            // Every endpoint answered without a success status (a missing file is the usual case).
            Error::ReleaseNotFound => (Some("ERR_UPDATER_CHANNEL_FILE_NOT_FOUND".to_owned()), None),
            Error::TargetNotFound(_) | Error::TargetsNotFound(_) => {
                (Some("ERR_UPDATER_NO_PUBLISHED_VERSIONS".to_owned()), None)
            }
            Error::Serialization(_) | Error::Semver(_) => (Some("ERR_UPDATER_INVALID_RELEASE_FEED".to_owned()), None),
            Error::Minisign(_) | Error::SignatureUtf8(_) | Error::Base64(_) => {
                (Some("ERR_UPDATER_INVALID_SIGNATURE".to_owned()), None)
            }
            Error::Network(text) => (None, network_status(text)),
            _ => (None, None),
        };
        BackendError { message, code, status }
    }

    /// The status of the plugin's `Network("Download request failed with status: 503 ...")`.
    fn network_status(text: &str) -> Option<u16> {
        text.split_whitespace().find_map(|word| word.parse::<u16>().ok().filter(|status| (100..600).contains(status)))
    }

    impl<R: Runtime> Backend for TauriBackend<R> {
        async fn check(&self) -> Result<Option<String>, BackendError> {
            let update = self.ask().await?;
            let version = update.as_ref().map(|update| update.version.clone());
            *self.found.lock().await = update;
            Ok(version)
        }

        async fn download(&self, progress: &(dyn Fn(f64) + Sync)) -> Result<(), BackendError> {
            // `#ensureCancellationToken`: the found update of the last check, else a new check.
            let mut found = self.found.lock().await;
            if found.is_none() {
                *found = self.ask().await?;
            }
            let update = found.as_ref().ok_or("No update was found.")?;
            *self.downloaded.lock().await = None;
            let mut received: u64 = 0;
            let bytes = update
                .download(
                    |chunk, total| {
                        received += chunk as u64;
                        if let Some(total) = total.filter(|total| *total > 0) {
                            progress(received as f64 * 100.0 / total as f64);
                        }
                    },
                    || {},
                )
                .await
                .map_err(error)?;
            *self.downloaded.lock().await = Some((update.clone(), bytes));
            Ok(())
        }

        async fn install(&self) -> Result<(), BackendError> {
            let mut downloaded = self.downloaded.lock().await;
            if !cfg!(windows) {
                let (update, bytes) = downloaded.as_ref().ok_or("The update is not downloaded.")?;
                update.install(bytes).map_err(error)?;
                (self.restart)(&self.app, None);
                return Ok(());
            }
            let (update, bytes) = downloaded.take().ok_or("The update is not downloaded.")?;
            (self.restart)(&self.app, Some(Box::new(move || update.install(bytes).map_err(|error| error.to_string()))));
            Ok(())
        }
    }
}

/// The app around the machine: the windows, the core's services, the quit.
pub struct ShellHost {
    pub app: tauri::AppHandle,
}

impl ShellHost {
    fn services(&self) -> Option<codebot_app_services::AppServices> {
        use tauri::Manager;
        self.app.try_state::<Arc<crate::core::Core>>().map(|core| core.app_services())
    }
}

impl Host for ShellHost {
    fn status_changed(&self, status: &Status) {
        crate::host_update::status_changed(status);
        if let Ok(value) = serde_json::to_value(status) {
            let _ = crate::shell::emit_to_app_windows(&self.app, "update:event", value);
        }
    }

    fn preference_changed(&self, preference: &Preference) {
        if let Ok(value) = serde_json::to_value(preference) {
            let _ = crate::shell::emit_to_app_windows(&self.app, "update:preference-event", value);
        }
    }

    fn readiness(&self) -> BoxFuture<'_, ReadinessInput> {
        Box::pin(async move {
            let Some(services) = self.services() else {
                return ReadinessInput { initialization_pending: true, ..ReadinessInput::default() };
            };
            let agents = services.agents();
            let mut agent_work = answered_work(agents.work_before_restart()).await;
            if crate::features::workflow_working(&self.app) {
                agent_work.push("routine-run".to_owned());
            }
            if !crate::features::agents_of_other_servers(&self.app).is_empty() {
                agent_work.push("agent-turn".to_owned());
            }
            ReadinessInput {
                agent_work,
                host_blockers: services.host().describe_restart_blockers().await,
                // The agents' browser actions (`browser.getControlState().sessions`).
                active_browser_controls: crate::browser::running_agent_calls(&self.app),
                active_file_transfers: services.servers().has_active_transfers().await,
                voice_in_use: crate::features::voice_in_use::held(&self.app).await,
                terminal_command: crate::terminal::command_running(),
                updater_busy: false,
                initialization_pending: !agents.initialization_succeeded(),
            }
        })
    }

    fn before_install(&self) -> BoxFuture<'_, Result<(), String>> {
        Box::pin(async {
            crate::features::lifecycle::record_exit("update");
            Ok(())
        })
    }

    fn install_failed(&self) {
        crate::features::lifecycle::continue_after_failed_install(&self.app);
    }

    fn siblings(&self) -> BoxFuture<'_, Result<Vec<Sibling>, String>> {
        Box::pin(async {
            if !cfg!(target_os = "macos") || !crate::features::packaged() {
                return Ok(Vec::new());
            }
            let executable = std::env::current_exe().map_err(|_| text::SIBLING_CHECK_FAILED.to_owned())?;
            let output = tokio::process::Command::new("/bin/ps")
                .args(["-axww", "-o", "pid=,ppid=,uid=,command="])
                .output()
                .await
                .ok()
                .filter(|output| output.status.success())
                .ok_or(text::SIBLING_CHECK_FAILED)?;
            let siblings =
                parse_siblings(&String::from_utf8_lossy(&output.stdout), &executable.to_string_lossy(), std::process::id());
            if !siblings.is_empty() {
                let list = siblings
                    .iter()
                    .map(|sibling| format!("pid {} (uid {})", sibling.pid, sibling.uid))
                    .collect::<Vec<_>>()
                    .join(", ");
                tracing::warn!(
                    "CodeBot update install refused: other CodeBot processes run from this application: {list}"
                );
            }
            Ok(siblings)
        })
    }

    fn relaunch(&self) {
        crate::host_update::before_relaunch(None);
        crate::features::lifecycle::relaunch(&self.app);
    }

    fn hold_routines(&self) {
        if let Some(services) = self.services() {
            services.agents().hold_routines();
        }
    }

    fn release_routines(&self) {
        if let Some(services) = self.services() {
            services.agents().release_routines();
        }
    }

    fn random(&self) -> f64 {
        // Not a secret: only the spread of the restart time. The clock's nanoseconds mixed with the process id.
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.subsec_nanos());
        let mixed =
            u64::from(nanos).wrapping_mul(6_364_136_223_846_793_005).wrapping_add(u64::from(std::process::id()));
        (mixed >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The options of the app's updater (`application-services.ts`).
pub fn shell_options(app: &tauri::AppHandle, user_data: &Path) -> Options {
    let executable = std::env::current_exe().unwrap_or_default();
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    // `join(app.getPath("exe"), "..", "..", "..")`: the `.app` of a packaged macOS app.
    let app_bundle = (platform == "darwin" && crate::features::packaged())
        .then(|| executable.ancestors().nth(3).map(Path::to_path_buf))
        .flatten();
    let app_image = std::env::var("APPIMAGE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    Options {
        current_version: app.package_info().version.to_string(),
        platform,
        unsupported_message: unsupported_message(&executable),
        preference_file: user_data.join(PREFERENCE_FILE),
        log_directory: Some(user_data.join("logs").join("update")),
        install_record: (platform == "darwin").then(|| user_data.join(INSTALL_RECORD_FILE)),
        routine_hold_file: Some(user_data.join(ROUTINE_HOLD_FILE)),
        app_bundle,
        app_image,
        current_uid: current_uid(),
        timing: Timing::default(),
    }
}

pub fn remove_old_installers(temp: &Path, app_name: &str, age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(temp) else { return 0 };
    entries.flatten().filter(|entry| remove_old_installer(entry, app_name, age).is_some()).count()
}

fn remove_old_installer(entry: &std::fs::DirEntry, app_name: &str, age: Duration) -> Option<()> {
    let name = entry.file_name().into_string().ok()?;
    let (version, random) = name.strip_prefix(app_name)?.strip_prefix('-')?.rsplit_once("-updater-")?;
    if !crate::features::start_attempts::is_valid_semver(version)
        || random.is_empty()
        || !random.chars().all(|c| c.is_ascii_alphanumeric())
        || !entry.file_type().ok()?.is_dir()
    {
        return None;
    }
    let folder = entry.path();
    let files: Vec<_> = std::fs::read_dir(&folder).ok()?.collect::<Result<_, _>>().ok()?;
    let [file] = files.as_slice() else { return None };
    let installer = format!("{app_name}-{version}-installer");
    let file_name = file.file_name().into_string().ok()?;
    let ours = file_name.strip_prefix(&installer).is_some_and(|end| matches!(end, ".exe" | ".msi"));
    let metadata = file.metadata().ok()?;
    if !ours || !metadata.is_file() || metadata.modified().ok()?.elapsed().ok()? < age {
        return None;
    }
    std::fs::remove_file(file.path()).ok()?;
    std::fs::remove_dir(&folder).ok()
}

pub fn remove_old_installers_later(app: &tauri::AppHandle) {
    if !cfg!(windows) || !crate::features::packaged() {
        return;
    }
    let app_name = app.package_info().name.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let removed = remove_old_installers(&std::env::temp_dir(), &app_name, OLD_INSTALLER_AGE);
        if removed > 0 {
            tracing::info!("Removed {removed} old update installers from the temp folder.");
        }
    });
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn current_uid() -> Option<u32> {
    // SAFETY: `getuid` has no preconditions.
    Some(unsafe { libc::getuid() })
}

#[cfg(not(unix))]
fn current_uid() -> Option<u32> {
    None
}

/// RFC 3339 UTC time with milliseconds, like JavaScript's `toISOString()`.
pub fn iso_from_unix_millis(millis: u64) -> String {
    let seconds = millis / 1000;
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let rest = seconds % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 { month_part + 3 } else { month_part - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        millis % 1000
    )
}

fn iso_from_time(time: SystemTime) -> String {
    iso_from_unix_millis(time.duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(0)))
}

fn now_iso() -> String {
    iso_from_time(SystemTime::now())
}

#[cfg(test)]
mod tests;
