//! The interface texts of the shell features (menus, tray, dialogs), in English as the catalog
//! `packages/i18n/src/messages/en/*.ts` has them (English is the only language of the catalog). The test compares
//! every text with the catalog.

pub const STOP_ALL_AGENTS: &str = "Stop all agents";
pub const CHECK_FOR_UPDATES: &str = "Check for Updates…";
pub const PREFERENCES: &str = "Settings…";
pub const ACTUAL_SIZE: &str = "Actual Size";
pub const ZOOM_IN: &str = "Zoom In";
pub const ZOOM_OUT: &str = "Zoom Out";
pub const QUIT: &str = "Quit CodeBot";
pub const QUIT_CONFIRM_TITLE: &str = "Quit CodeBot?";
pub const QUIT_CONFIRM_BODY: &str = "Agents and routines stop until you open CodeBot again.";
pub const QUIT_CONFIRM: &str = "Quit";
pub const CLOSE_WORKING_ONE: &str = "{count} agent is still working";
pub const CLOSE_WORKING_OTHER: &str = "{count} agents are still working";
pub const CLOSE_WORKING_BODY: &str =
    "If you quit CodeBot, the agents stop. Keep it running to let them finish. To show the window again, open CodeBot.";
pub const CLOSE_KEEP_RUNNING: &str = "Keep Running";
pub const TRAY_OPEN: &str = "Open CodeBot";
pub const TRAY_QUIT: &str = "Quit CodeBot";
pub const QUIT_COMPLETELY: &str = "Quit CodeBot Completely";
pub const TRAY_TOOLTIP: &str = "CodeBot";
pub const CANCEL: &str = "Cancel";
pub const OK: &str = "OK";
pub const REMOTE_TRAY_TOOLTIP: &str = "CodeBot: remote control is on";
pub const REMOTE_CONTROLLED_BY: &str = "{name} controls this computer";
pub const REMOTE_STOP_ALL: &str = "Stop all remote control";
pub const REMOTE_QUESTION_TITLE: &str = "{name} wants to control this computer";
pub const REMOTE_QUESTION_DETAIL: &str = "{name} will see your screen and can use your mouse and keyboard. If you do not answer in 30 seconds, CodeBot refuses the request.";
pub const REMOTE_ALLOW: &str = "Allow";
pub const REMOTE_DENY: &str = "Deny";
pub const REMOTE_STARTED_TITLE: &str = "Remote control started";
pub const REMOTE_STARTED_BODY: &str = "{name} controls this computer now.";
pub const COPY_LINK: &str = "Copy Link";
pub const COPY_IMAGE: &str = "Copy Image";
pub const COPY_IMAGE_ADDRESS: &str = "Copy Image Address";
pub const UNDO: &str = "Undo";
pub const REDO: &str = "Redo";
pub const CUT: &str = "Cut";
pub const COPY: &str = "Copy";
pub const PASTE: &str = "Paste";
pub const PASTE_AND_MATCH_STYLE: &str = "Paste and Match Style";
pub const DELETE: &str = "Delete";
pub const SELECT_ALL: &str = "Select All";
pub const CLEAR: &str = "Clear";
pub const RESTARTED_TITLE: &str = "CodeBot was restarted";
pub const RESTART_GAVE_UP_TITLE: &str = "Automatic restart stopped";
pub const RESTART_GAVE_UP_BODY: &str =
    "CodeBot stopped unexpectedly or froze too many times in 2 hours, so it did not restart itself again. Restart your computer if this continues.";
pub const LOW_MEMORY_TITLE: &str = "Your computer is almost out of memory";
pub const LOW_MEMORY_BODY: &str = "{program} uses {size}. Close programs that you do not need.";
pub const RENDERER_STOPPED_TITLE: &str = "CodeBot stopped working";
pub const RENDERER_STOPPED_BODY: &str = "The window stopped several times. Your chats are saved, and your agents keep working.";
pub const RENDERER_STOPPED_RELOAD: &str = "Reload";
pub const START_FAILED_TITLE: &str = "CodeBot couldn’t start";
pub const START_FAILED_BODY: &str =
    "{message}\n\nYour local data was not reset or overwritten. See the troubleshooting guide for recovery steps.";
pub const DATA_DAMAGED: &str = "The file with your data is damaged ({error}).";
pub const NEWER_DATA_TITLE: &str = "Install the latest CodeBot";
pub const NEWER_DATA_BODY: &str = "A newer version of CodeBot saved your data, and this version ({version}) cannot open it. Install the latest version to open your data.\n\nYour local data was not reset or overwritten.";
pub const RECOVERY_WINDOW_TITLE: &str = "CodeBot recovery";
pub const RECOVERY_TITLE: &str = "CodeBot did not open";
pub const RECOVERY_BODY_ONE: &str =
    "CodeBot {version} stopped before it opened, {count} time in a row. Your local data was not reset or overwritten.";
pub const RECOVERY_BODY_OTHER: &str =
    "CodeBot {version} stopped before it opened, {count} times in a row. Your local data was not reset or overwritten.";
pub const RECOVERY_HINT: &str =
    "Try again, or install the last version that opened. To get help, export the diagnostics and send the file with your report.";
pub const RECOVERY_HINT_LATEST: &str = "CodeBot found no earlier version that can open your data. Try again, or install the latest version. To get help, export the diagnostics and send the file with your report.";
pub const RECOVERY_RETRY: &str = "Try again";
pub const RECOVERY_PREVIOUS_VERSION: &str = "Download previous version";
pub const RECOVERY_LATEST_VERSION: &str = "Download latest version";
pub const RECOVERY_EXPORT_DIAGNOSTICS: &str = "Export diagnostics";
pub const RECOVERY_OPEN_DATA_FOLDER: &str = "Open data folder";
pub const RECOVERY_QUIT: &str = "Quit";
pub const RECOVERY_DIAGNOSTICS_SAVED: &str = "The diagnostics file is saved.";
pub const RECOVERY_ACTION_FAILED: &str = "CodeBot could not do this action.";
pub const JSON_DOCUMENT_FILTER: &str = "JSON document";

/// `menu.closeWorkingTitle` with `{count}` (English plural rules: one for 1, other for the rest).
pub fn close_working_title(count: usize) -> String {
    let pattern = if count == 1 { CLOSE_WORKING_ONE } else { CLOSE_WORKING_OTHER };
    pattern.replace("{count}", &count.to_string())
}

/// `startup.recoveryBody` with `{version}` and `{count}` (English plural rules).
pub fn recovery_body(version: &str, count: u64) -> String {
    let pattern = if count == 1 { RECOVERY_BODY_ONE } else { RECOVERY_BODY_OTHER };
    pattern.replace("{version}", version).replace("{count}", &count.to_string())
}

/// `remoteDesktop.host.trayControlledBy` with `{name}`.
pub fn remote_controlled_by(name: &str) -> String {
    REMOTE_CONTROLLED_BY.replace("{name}", name)
}

pub fn restarted_body(froze: bool, agents: usize) -> String {
    let what = if froze { "froze" } else { "stopped unexpectedly" };
    let agents = match agents {
        0 => "No agent was working.".to_owned(),
        1 => "1 agent continues.".to_owned(),
        count => format!("{count} agents continue."),
    };
    format!("CodeBot {what} and was restarted. {agents}")
}

pub fn low_memory_body(program: &str, size: &str) -> String {
    LOW_MEMORY_BODY.replace("{size}", size).replace("{program}", program)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(file: &str) -> String {
        std::fs::read_to_string(format!("{}/../../packages/i18n/src/messages/en/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[test]
    fn texts_match_the_english_catalog() {
        let menu = catalog("menu.ts");
        for (key, value) in [
            ("menu.stopAllAgents", STOP_ALL_AGENTS),
            ("menu.checkForUpdates", CHECK_FOR_UPDATES),
            ("menu.preferences", PREFERENCES),
            ("menu.actualSize", ACTUAL_SIZE),
            ("menu.zoomIn", ZOOM_IN),
            ("menu.zoomOut", ZOOM_OUT),
            ("menu.quit", QUIT),
            ("menu.quitConfirmTitle", QUIT_CONFIRM_TITLE),
            ("menu.quitConfirmBody", QUIT_CONFIRM_BODY),
            ("menu.quitConfirm", QUIT_CONFIRM),
            ("menu.closeKeepRunning", CLOSE_KEEP_RUNNING),
            ("menu.trayOpen", TRAY_OPEN),
            ("menu.trayQuit", TRAY_QUIT),
            ("menu.quitCompletely", QUIT_COMPLETELY),
            ("menu.trayTooltip", TRAY_TOOLTIP),
            ("menu.copyLink", COPY_LINK),
            ("menu.copyImage", COPY_IMAGE),
            ("menu.copyImageAddress", COPY_IMAGE_ADDRESS),
            ("menu.undo", UNDO),
            ("menu.redo", REDO),
            ("menu.cut", CUT),
            ("menu.copy", COPY),
            ("menu.paste", PASTE),
            ("menu.pasteAndMatchStyle", PASTE_AND_MATCH_STYLE),
            ("menu.delete", DELETE),
            ("menu.selectAll", SELECT_ALL),
            ("menu.clear", CLEAR),
        ] {
            let line = format!("\"{key}\": {}", serde_json::to_string(value).unwrap());
            assert!(menu.contains(&line), "{key} changed in the catalog");
        }
        assert!(menu.contains(&format!("\"menu.closeWorkingBody\":\n    {}", serde_json::to_string(CLOSE_WORKING_BODY).unwrap())));
        assert!(menu.contains(&format!(
            "\"menu.closeWorkingTitle\": {{ one: {}, other: {} }}",
            serde_json::to_string(CLOSE_WORKING_ONE).unwrap(),
            serde_json::to_string(CLOSE_WORKING_OTHER).unwrap()
        )));
        let window = catalog("window.ts");
        for (key, value) in [
            ("window.rendererStoppedTitle", RENDERER_STOPPED_TITLE),
            ("window.rendererStoppedBody", RENDERER_STOPPED_BODY),
            ("window.rendererStoppedReload", RENDERER_STOPPED_RELOAD),
        ] {
            assert!(window.contains(&format!("\"{key}\": {}", serde_json::to_string(value).unwrap())), "{key} changed in the catalog");
        }
        let notification = catalog("notification.ts");
        for (key, value) in [("notification.lowMemory", LOW_MEMORY_TITLE), ("notification.lowMemoryBody", LOW_MEMORY_BODY)] {
            assert!(notification.contains(&format!("\"{key}\": {}", serde_json::to_string(value).unwrap())), "{key} changed in the catalog");
        }
        let startup = catalog("startup.ts");
        for (key, value) in [
            ("startup.failedTitle", START_FAILED_TITLE),
            ("startup.failedBody", START_FAILED_BODY),
            ("startup.dataDamaged", DATA_DAMAGED),
            ("startup.noRoomForCopy", codebot_db::schema::NO_ROOM_FOR_COPY_MESSAGE),
            ("startup.olderCopies", codebot_db::schema::OLD_COPIES_MESSAGE),
            ("startup.newerDataTitle", NEWER_DATA_TITLE),
            ("startup.newerDataBody", NEWER_DATA_BODY),
            ("startup.recoveryWindowTitle", RECOVERY_WINDOW_TITLE),
            ("startup.recoveryTitle", RECOVERY_TITLE),
            ("startup.recoveryHint", RECOVERY_HINT),
            ("startup.recoveryHintLatest", RECOVERY_HINT_LATEST),
            ("startup.recoveryRetry", RECOVERY_RETRY),
            ("startup.recoveryPreviousVersion", RECOVERY_PREVIOUS_VERSION),
            ("startup.recoveryLatestVersion", RECOVERY_LATEST_VERSION),
            ("startup.recoveryExportDiagnostics", RECOVERY_EXPORT_DIAGNOSTICS),
            ("startup.recoveryOpenDataFolder", RECOVERY_OPEN_DATA_FOLDER),
            ("startup.recoveryQuit", RECOVERY_QUIT),
            ("startup.recoveryDiagnosticsSaved", RECOVERY_DIAGNOSTICS_SAVED),
            ("startup.recoveryActionFailed", RECOVERY_ACTION_FAILED),
        ] {
            let value = serde_json::to_string(value).unwrap();
            assert!(
                startup.contains(&format!("\"{key}\": {value}")) || startup.contains(&format!("\"{key}\":\n    {value}")),
                "{key} changed in the catalog"
            );
        }
        assert!(startup.contains(&format!(
            "\"startup.recoveryBody\": {{\n    one: {},\n    other:\n      {},\n  }}",
            serde_json::to_string(RECOVERY_BODY_ONE).unwrap(),
            serde_json::to_string(RECOVERY_BODY_OTHER).unwrap()
        )));
        assert!(catalog("dialog.ts").contains(&format!("\"dialog.filter.jsonDocument\": {}", serde_json::to_string(JSON_DOCUMENT_FILTER).unwrap())));
        assert!(catalog("common.ts").contains(&format!("\"common.cancel\": {}", serde_json::to_string(CANCEL).unwrap())));
        assert!(catalog("browser.ts").contains(&format!("\"browser.liveView.dialog.ok\": {}", serde_json::to_string(OK).unwrap())));
        let remote = catalog("remoteDesktop.ts");
        for (key, value) in [
            ("remoteDesktop.host.trayTooltip", REMOTE_TRAY_TOOLTIP),
            ("remoteDesktop.host.trayControlledBy", REMOTE_CONTROLLED_BY),
            ("remoteDesktop.host.stopAll", REMOTE_STOP_ALL),
            ("remoteDesktop.host.questionTitle", REMOTE_QUESTION_TITLE),
            ("remoteDesktop.host.questionDetail", REMOTE_QUESTION_DETAIL),
            ("remoteDesktop.host.allow", REMOTE_ALLOW),
            ("remoteDesktop.host.deny", REMOTE_DENY),
            ("remoteDesktop.host.startedTitle", REMOTE_STARTED_TITLE),
            ("remoteDesktop.host.startedBody", REMOTE_STARTED_BODY),
        ] {
            let value = serde_json::to_string(value).unwrap();
            let there = remote.contains(&format!("\"{key}\": {value}")) || remote.contains(&format!("\"{key}\":\n    {value}"));
            assert!(there, "{key} changed");
        }
    }

    #[test]
    fn the_plural_and_the_name() {
        assert_eq!(close_working_title(1), "1 agent is still working");
        assert_eq!(close_working_title(0), "0 agents are still working");
        assert_eq!(close_working_title(3), "3 agents are still working");
        assert_eq!(remote_controlled_by("Ada"), "Ada controls this computer");
        assert_eq!(recovery_body("1.0.0", 1), "CodeBot 1.0.0 stopped before it opened, 1 time in a row. Your local data was not reset or overwritten.");
        assert!(recovery_body("1.0.0", 4).contains(", 4 times in a row."));
    }
}
