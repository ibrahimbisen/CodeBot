//! The updater of this app for the Team API peers (`options.admin.update`, `release` and `restart` of the TS host):
//! an owner or admin of this server updates or restarts this app from another computer ("My computers"). The routes,
//! the role check and the wire shapes are in `codebot_host::api_routes::host_update`; this file answers them with the
//! shell's updater ([`crate::update::Updates`]) and the relaunch of `features::lifecycle`.
//!
//! The peers hear `host-restart` events: `waiting` while a requested restart waits for work, `restarting` just before
//! the app quits to install the update or to restart, and `none` after. A peer keeps the server as "restarting" while
//! it reconnects, so its remote desktop and its row in "My computers" wait for this app to come back.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use codebot_host::api_routes::host_update::{RestartMode, Requester, TeamHostUpdate, UpdateRefusal};
use codebot_host::ports::BoxFuture;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::update::{self, Phase, Status};

/// The function that sends a `host-restart` event to the peers (set once the port is installed).
static ANNOUNCER: OnceLock<codebot_core::channels::host::HostRestartAnnouncer> = OnceLock::new();
/// A restart of the app was asked: a second request answers "already restarting".
static RESTARTING: AtomicBool = AtomicBool::new(false);
/// The time of the last restart request that work refused: a second request soon after it restarts anyway.
/// It is kept per member and per list of work, so one member's refusal never confirms another's request.
static LAST_REFUSED: std::sync::Mutex<Vec<(String, std::time::Instant)>> = std::sync::Mutex::new(Vec::new());
/// How long a second restart request counts as the answer "restart anyway".
const CONFIRM_WINDOW: Duration = Duration::from_secs(120);
/// The time the restart answer has to reach the peer before the quit starts.
const RESTART_DELAY: Duration = Duration::from_millis(700);

/// Installs the port on the host's Team API (not in the shell's test mode).
pub fn start(app: &AppHandle) {
    if crate::shell::test_mode() {
        return;
    }
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let Some(context) = core.context() else { return };
    let announcer =
        codebot_core::channels::host::install_team_host_update(context, Arc::new(ShellHostUpdate { app: app.clone() }));
    let _ = ANNOUNCER.set(announcer);
    if let Some(native) = app.try_state::<Arc<crate::native::Native>>() {
        status_changed(&native.updates().status());
    }
}

fn announce(state: &str, version: Option<&str>) {
    if let Some(announcer) = ANNOUNCER.get() {
        announcer(state, version);
    }
}

/// The `host-restart` state of an updater status.
pub fn restart_state(status: &Status) -> &'static str {
    if status.phase == Phase::Installing {
        "restarting"
    } else if status.scheduled_restart.is_some()
        || status.idle_restart.as_ref().is_some_and(|idle| idle.error.is_none())
    {
        "waiting"
    } else {
        "none"
    }
}

/// Each new updater status (`ShellHost::status_changed`): the peers hear when this app waits to restart or restarts.
pub fn status_changed(status: &Status) {
    if RESTARTING.load(Ordering::SeqCst) {
        return;
    }
    announce(restart_state(status), status.available_version.as_deref());
}

/// Before the app quits to restart (any reason): the peers hear `restarting`.
pub fn before_relaunch(version: Option<&str>) {
    RESTARTING.store(true, Ordering::SeqCst);
    announce("restarting", version);
}

/// `HostUpdateStatus` of the updater (`RequestedUpdate.snapshot()`).
pub fn snapshot(status: &Status, auto_download: bool, auto_install: bool, allowed: bool) -> Value {
    let restart = status.scheduled_restart.as_ref().map(|restart| {
        json!({
            "requestedBy": restart.requested_by,
            "mode": restart.mode,
            "waitingFor": restart.waiting_for,
        })
    });
    json!({
        "phase": status.phase,
        "currentVersion": status.current_version,
        "availableVersion": status.available_version,
        "progress": status.progress.map(|progress| progress.min(100)),
        "errorCode": status.error_code,
        "remoteUpdates": if allowed { "allowed" } else { "disabled" },
        "autoDownload": auto_download,
        "autoInstall": auto_install,
        "restart": restart,
    })
}

/// `HostReleaseStatus` of the updater.
pub fn release_status(status: &Status) -> Value {
    let (phase, method) = match status.phase {
        Phase::Unsupported => ("unavailable", "unavailable"),
        Phase::Idle => ("idle", "self-update"),
        Phase::Checking => ("checking", "self-update"),
        Phase::UpToDate => ("up-to-date", "self-update"),
        Phase::Error if status.available_version.is_none() => ("error", "self-update"),
        _ => ("available", "self-update"),
    };
    let latest = status
        .available_version
        .clone()
        .or_else(|| (status.phase == Phase::UpToDate).then(|| status.current_version.clone()));
    json!({ "currentVersion": status.current_version, "latestVersion": latest, "phase": phase, "method": method })
}

/// The refusal of the updater as an HTTP answer: remote updates off is 403, the other refusals 409.
fn refusal(message: String) -> UpdateRefusal {
    let status = if message == update::text::REMOTE_DISABLED { 403 } else { 409 };
    UpdateRefusal::new(status, message)
}

struct ShellHostUpdate {
    app: AppHandle,
}

impl ShellHostUpdate {
    fn native(&self) -> Result<Arc<crate::native::Native>, UpdateRefusal> {
        self.app
            .try_state::<Arc<crate::native::Native>>()
            .map(|native| Arc::clone(native.inner()))
            .ok_or_else(|| UpdateRefusal::new(409, update::text::UNSUPPORTED))
    }

    fn snapshot_of(&self, native: &crate::native::Native) -> Value {
        let (auto_download, auto_install, allowed) = native.updates().remote_settings();
        snapshot(&native.updates().status(), auto_download, auto_install, allowed)
    }
}

impl TeamHostUpdate for ShellHostUpdate {
    fn status(&self) -> BoxFuture<'_, Result<Value, UpdateRefusal>> {
        Box::pin(async move {
            let native = self.native()?;
            Ok(self.snapshot_of(&native))
        })
    }

    fn check(&self) -> BoxFuture<'_, Result<Value, UpdateRefusal>> {
        Box::pin(async move {
            let native = self.native()?;
            native.updates().check_for_member().map_err(refusal)?;
            Ok(self.snapshot_of(&native))
        })
    }

    fn start(&self, member: Requester, mode: RestartMode) -> BoxFuture<'_, Result<Value, UpdateRefusal>> {
        Box::pin(async move {
            let native = self.native()?;
            let mode = match mode {
                RestartMode::WhenIdle => update::RestartMode::WhenIdle,
                RestartMode::Now => update::RestartMode::Now,
            };
            native.updates().request_from_member(member.id, member.name, mode).map_err(refusal)?;
            Ok(self.snapshot_of(&native))
        })
    }

    fn cancel(&self) -> BoxFuture<'_, Result<Value, UpdateRefusal>> {
        Box::pin(async move {
            let native = self.native()?;
            native.updates().cancel_scheduled_restart().map_err(refusal)?;
            Ok(self.snapshot_of(&native))
        })
    }

    fn settings(&self, auto_download: Option<bool>, auto_install: Option<bool>) -> BoxFuture<'_, Result<Value, UpdateRefusal>> {
        Box::pin(async move {
            let native = self.native()?;
            let change = update::PreferenceChange { auto_download, auto_install, ..Default::default() };
            native.updates().change_settings(change).map_err(refusal)?;
            Ok(self.snapshot_of(&native))
        })
    }

    fn release_status(&self) -> BoxFuture<'_, Value> {
        Box::pin(async move {
            match self.native() {
                Ok(native) => release_status(&native.updates().status()),
                Err(_) => json!({ "currentVersion": env!("CARGO_PKG_VERSION"), "latestVersion": null, "phase": "unavailable", "method": "unavailable" }),
            }
        })
    }

    fn release_check(&self) -> BoxFuture<'_, Value> {
        Box::pin(async move {
            match self.native() {
                Ok(native) => {
                    let status = native.updates().check().await;
                    release_status(&status)
                }
                Err(_) => json!({ "currentVersion": env!("CARGO_PKG_VERSION"), "latestVersion": null, "phase": "unavailable", "method": "unavailable" }),
            }
        })
    }

    fn can_restart(&self) -> bool {
        // An unpackaged run cannot start itself again: a restart would only quit it.
        crate::features::packaged()
    }

    fn restart(&self, member: Requester) -> BoxFuture<'_, Result<(), UpdateRefusal>> {
        Box::pin(async move {
            if let Ok(native) = self.native() {
                native.updates().assert_remote_allowed().map_err(refusal)?;
            }
            if let Ok(native) = self.native()
                && native.updates().status().phase == Phase::Installing
            {
                return Err(UpdateRefusal::new(409, update::text::RESTART_STARTED));
            }
            if let Ok(native) = self.native() {
                let blockers = native.updates().restart_blockers().await;
                if !blockers.is_empty() && !confirmed_again(&member.id, &blockers) {
                    return Err(UpdateRefusal::new(409, work_running_message(&blockers)));
                }
            }
            if RESTARTING.swap(true, Ordering::SeqCst) {
                return Err(UpdateRefusal::new(409, update::text::ALREADY_RESTARTING));
            }
            tracing::info!("Member {} asked to restart CodeBot.", member.id);
            announce("restarting", None);
            let app = self.app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(RESTART_DELAY).await;
                crate::features::lifecycle::relaunch(&app);
            });
            Ok(())
        })
    }
}

/// The first request that work refuses starts the window; a second one inside it is the "restart anyway".
fn confirmed_again(member_id: &str, blockers: &[String]) -> bool {
    let mut list = blockers.to_vec();
    list.sort();
    let key = format!("{member_id}\u{1}{}", list.join("\u{1}"));
    let mut refused = LAST_REFUSED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    refused.retain(|(_, at)| at.elapsed() <= CONFIRM_WINDOW);
    if let Some(index) = refused.iter().position(|(known, _)| *known == key) {
        refused.remove(index);
        true
    } else {
        refused.push((key, std::time::Instant::now()));
        false
    }
}

/// The work that a restart waits for, in the words of `server.update.reason.*` (a test compares them).
fn work_words(reason: &str) -> &'static str {
    match reason {
        "agent-turn" => "an agent turn",
        "queued-delivery" => "a queued message",
        "drain-task" => "background agent work",
        "routine-run" => "a routine run",
        "channel-work" => "channel work",
        "provider-process" => "a provider process",
        "remote-desktop" => "a remote desktop session",
        "browser-view" => "a browser view",
        "file-transfer" => "a file transfer",
        "browser-control" => "browser control by an agent",
        "voice" => "a voice recording or voice chat",
        "terminal" => "a command in the terminal",
        "update-operation" => "another update step",
        "initialization" => "the start of CodeBot",
        _ => "other work",
    }
}

/// The refusal that names the work a restart would stop.
fn work_running_message(blockers: &[String]) -> String {
    let mut work: Vec<&str> = blockers.iter().map(|reason| work_words(reason)).collect();
    work.dedup();
    format!(
        "Work is running on this computer ({}). A restart stops it. To restart anyway, restart again within 2 minutes.",
        work.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{IdleRestart, IdleTarget, ScheduledRestart};

    fn status(phase: Phase) -> Status {
        Status {
            phase,
            current_version: "0.80.1".into(),
            available_version: Some("0.80.2".into()),
            progress: Some(140),
            checked_at: None,
            message: None,
            error_code: None,
            scheduled_restart: None,
            idle_restart: None,
            required_version: None,
        }
    }

    #[test]
    fn the_restart_state_follows_the_updater() {
        assert_eq!(restart_state(&status(Phase::Ready)), "none");
        assert_eq!(restart_state(&status(Phase::Installing)), "restarting");
        let mut waiting = status(Phase::Ready);
        waiting.scheduled_restart =
            Some(ScheduledRestart { requested_by: Some("Ann".into()), mode: update::RestartMode::Now, waiting_for: vec![] });
        assert_eq!(restart_state(&waiting), "waiting");
        let mut idle = status(Phase::Ready);
        idle.idle_restart = Some(IdleRestart { target: IdleTarget::Update, waiting_for: vec![], error: Some("x".into()) });
        assert_eq!(restart_state(&idle), "none");
    }

    #[test]
    fn a_refused_restart_names_the_work_in_plain_words() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/i18n/src/messages/en/server.ts");
        let catalog = std::fs::read_to_string(path).unwrap();
        let reasons = codebot_host::api_routes::host_update::WAIT_REASONS;
        for reason in reasons.iter().chain(&["voice", "terminal"]) {
            let mut key = String::new();
            for (index, part) in reason.split('-').enumerate() {
                let (first, rest) = part.split_at(1);
                key.push_str(&if index == 0 { part.to_owned() } else { first.to_uppercase() + rest });
            }
            let entry = format!("\"server.update.reason.{key}\": \"{}\"", work_words(reason));
            assert!(catalog.contains(&entry), "{entry}");
        }
        let message = work_running_message(&["agent-turn".into(), "browser-view".into()]);
        assert!(message.contains("(an agent turn, a browser view)"), "{message}");
    }

    #[test]
    fn the_snapshot_has_the_contract_shape() {
        let mut ready = status(Phase::Ready);
        ready.scheduled_restart = Some(ScheduledRestart {
            requested_by: Some("Ann".into()),
            mode: update::RestartMode::Now,
            waiting_for: vec!["agent-turn".into()],
        });
        let value = snapshot(&ready, true, false, true);
        assert_eq!(
            value,
            json!({
                "phase": "ready",
                "currentVersion": "0.80.1",
                "availableVersion": "0.80.2",
                "progress": 100,
                "errorCode": null,
                "remoteUpdates": "allowed",
                "autoDownload": true,
                "autoInstall": false,
                "restart": { "requestedBy": "Ann", "mode": "now", "waitingFor": ["agent-turn"] },
            })
        );
        assert_eq!(snapshot(&status(Phase::Idle), false, false, false)["remoteUpdates"], "disabled");
    }

    #[test]
    fn the_release_status_has_the_contract_shape() {
        assert_eq!(
            release_status(&status(Phase::Downloading)),
            json!({ "currentVersion": "0.80.1", "latestVersion": "0.80.2", "phase": "available", "method": "self-update" })
        );
        let mut current = status(Phase::UpToDate);
        current.available_version = None;
        assert_eq!(release_status(&current)["latestVersion"], "0.80.1");
        assert_eq!(release_status(&status(Phase::Unsupported))["method"], "unavailable");
    }
}
