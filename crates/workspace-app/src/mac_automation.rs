//! `mac-automation:request` (`requestMacAutomation` of `src/main/mac-automation.ts`): asks macOS for the Apple Events
//! (Automation) permission of each Apple app, one after the other. Each app gets `osascript -e <script>`: the script
//! counts the app's windows (the first Apple Event shows the system prompt) and quits the app again when it was not
//! running. No error: `granted`; `-1743` in the error output (`errAEEventNotPermitted`): `denied`; any other failure
//! (also the time limit of 120 s): `failed`. On another system every app is `failed` and nothing runs.
use crate::{inputs, spawned};
use codebot_app_services::ServiceError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

/// The request channel of the group.
pub const REQUEST: &str = "mac-automation:request";

/// `BUNDLE_IDS`.
pub const BUNDLE_IDS: [(&str, &str); 7] = [
    ("calendar", "com.apple.iCal"),
    ("contacts", "com.apple.AddressBook"),
    ("mail", "com.apple.mail"),
    ("notes", "com.apple.Notes"),
    ("reminders", "com.apple.reminders"),
    ("messages", "com.apple.MobileSMS"),
    ("safari", "com.apple.Safari"),
];

/// `PROMPT_DEADLINE_MS`: the user has this long to answer the system prompt.
pub const PROMPT_DEADLINE: Duration = Duration::from_millis(120_000);

/// `NOT_AUTHORIZED`.
const NOT_AUTHORIZED: &str = "-1743";

/// `automationScript(bundleId)`.
pub fn automation_script(bundle_id: &str) -> String {
    let app = format!("application id \"{bundle_id}\"");
    [
        format!("set wasRunning to {app} is running"),
        format!("tell {app} to count windows"),
        "if not wasRunning then".to_owned(),
        "try".to_owned(),
        format!("tell {app} to quit"),
        "end try".to_owned(),
        "end if".to_owned(),
    ]
    .join("\n")
}

fn bundle_id(target: &str) -> Option<&'static str> {
    BUNDLE_IDS.iter().find(|(name, _)| *name == target).map(|(_, id)| *id)
}

/// How the requests run: the program (`osascript`, found on `PATH`), the time limit and whether this is macOS
/// (`process.platform === "darwin"`). Tests use a fake program and a short limit.
#[derive(Debug, Clone)]
pub struct MacAutomation {
    pub program: OsString,
    pub deadline: Duration,
    pub mac: bool,
}

impl Default for MacAutomation {
    fn default() -> Self {
        Self { program: OsString::from("osascript"), deadline: PROMPT_DEADLINE, mac: cfg!(target_os = "macos") }
    }
}

impl MacAutomation {
    /// `requestMacAutomation(platform, targets)`: `[{ target, status }]` in the order of `targets` (already checked
    /// and without repeats, `inputs::mac_automation_targets`).
    pub async fn request(&self, targets: &[String]) -> Vec<Value> {
        let mut results = Vec::with_capacity(targets.len());
        for target in targets {
            let status = if self.mac { self.request_one(target).await } else { "failed" };
            results.push(json!({ "target": target, "status": status }));
        }
        results
    }

    /// `mac-automation:request` with the renderer's argument: `parseMacAutomationTargets`, then the requests.
    pub async fn call(&self, params: &Value) -> Result<Value, ServiceError> {
        let targets = inputs::mac_automation_targets(Some(params))?;
        Ok(Value::Array(self.request(&targets).await))
    }

    async fn request_one(&self, target: &str) -> &'static str {
        let Some(bundle_id) = bundle_id(target) else {
            return "failed";
        };
        match self.run(&automation_script(bundle_id)).await {
            Ok(()) => "granted",
            Err(failure) if failure.stderr.contains(NOT_AUTHORIZED) => "denied",
            Err(failure) => {
                tracing::warn!(target, cause = %failure.cause, "macOS Automation access could not be requested.");
                "failed"
            }
        }
    }

    /// `execFile(program, ["-e", script], { timeout })`: Ok when the program ran and exited with 0.
    async fn run(&self, script: &str) -> Result<(), Failure> {
        // No console flag: macOS only.
        let mut command = tokio::process::Command::new(&self.program);
        command.arg("-e").arg(script).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        // A cancelled request (the window went away) ends the prompt's process, as the TS abort signal does.
        command.kill_on_drop(true);
        let child = command.spawn().map_err(|error| Failure { cause: error.to_string(), stderr: String::new() })?;
        let pid = child.id();
        let output = tokio::time::timeout(self.deadline, child.wait_with_output()).await;
        match output {
            Err(_) => {
                // Node ends a child past its time limit with SIGTERM; dropping the future kills what is left.
                terminate(pid);
                Err(Failure { cause: "the time limit passed".to_owned(), stderr: String::new() })
            }
            Ok(Err(error)) => Err(Failure { cause: error.to_string(), stderr: String::new() }),
            Ok(Ok(output)) => {
                let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
                if output.status.success() {
                    Ok(())
                } else {
                    Err(Failure { cause: format!("the program ended with {}", output.status), stderr })
                }
            }
        }
    }
}

struct Failure {
    cause: String,
    stderr: String,
}

/// Registers the channel of the group. A request runs to its end even when its caller goes away (as the Electron
/// handler's promise: the prompts stay until the user answers them).
pub fn register(registry: &mut Registry, automation: &Arc<MacAutomation>) {
    let automation = Arc::clone(automation);
    registry.register(REQUEST, move |call| {
        let automation = Arc::clone(&automation);
        spawned(async move { automation.call(&call.params).await })
    });
}

#[cfg(unix)]
fn terminate(pid: Option<u32>) {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        let _ = kill(Pid::from_raw(pid), Signal::SIGTERM);
    }
}

#[cfg(not(unix))]
fn terminate(_pid: Option<u32>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_is_the_one_of_the_app() {
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/mac-automation.ts")).unwrap();
        for (target, id) in BUNDLE_IDS {
            assert!(source.contains(&format!("  {target}: \"{id}\",")), "{target}");
        }
        assert!(source.contains("const PROMPT_DEADLINE_MS = 120_000;"));
        assert!(source.contains("const NOT_AUTHORIZED = \"-1743\";"));
        assert_eq!(
            automation_script("com.apple.Notes"),
            "set wasRunning to application id \"com.apple.Notes\" is running\ntell application id \"com.apple.Notes\" to count windows\nif not wasRunning then\ntry\ntell application id \"com.apple.Notes\" to quit\nend try\nend if"
        );
    }

    #[tokio::test]
    async fn another_system_fails_every_app_without_a_process() {
        let automation =
            MacAutomation { program: OsString::from("/nonexistent/osascript"), mac: false, ..MacAutomation::default() };
        let results = automation.request(&["mail".to_owned(), "notes".to_owned()]).await;
        assert_eq!(
            results,
            [json!({ "target": "mail", "status": "failed" }), json!({ "target": "notes", "status": "failed" })]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_prompt_past_its_time_limit_fails_and_its_process_ends() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (program, pid_file) = (dir.path().join("osascript"), dir.path().join("pid"));
        std::fs::write(&program, format!("#!/bin/sh\necho $$ > '{}'\nexec sleep 30\n", pid_file.display())).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let automation = MacAutomation { program: program.into(), deadline: Duration::from_millis(300), mac: true };
        let started = std::time::Instant::now();
        assert_eq!(automation.request(&["mail".to_owned()]).await, [json!({ "target": "mail", "status": "failed" })]);
        assert!(started.elapsed() < Duration::from_secs(10));
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let ended = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err()
        });
        assert!(ended, "the prompt's process ended");
    }

    #[tokio::test]
    async fn a_missing_program_is_a_failure() {
        let automation =
            MacAutomation { program: OsString::from("/nonexistent/osascript"), mac: true, ..MacAutomation::default() };
        assert_eq!(
            automation.request(&["safari".to_owned()]).await,
            [json!({ "target": "safari", "status": "failed" })]
        );
    }
}
