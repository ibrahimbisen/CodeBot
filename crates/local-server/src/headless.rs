//! The headless process: the Tauri binary started by the desktop app as one of its local servers.
//!
//! [`take_child`] runs first in `main` (while the process has one thread): it always removes the five
//! `CODEBOT_LOCAL_SERVER_*` variables (`takeLocalServerChildEnvironment`), and for a child it sets `CODEBOT_USER_DATA`
//! to the child's data folder (`--user-data-dir=`; an inherited value of the desktop app must not win) and applies the
//! server time zone. Tauri is never built for a child (no window, Dock icon, menu, tray, deep links, single-instance
//! plugin, updater, notifications, first-run migration, start recovery, run marker or start attempts).
//!
//! The shell then, in Electron's order: holds the data folder ([`Child::hold_folder`]: `requestSingleInstanceLock`;
//! held elsewhere: a warning and exit 0), starts its log and its core on that folder, and calls [`Child::serve`]: the
//! stop signals, the control input (its end or a read error is the stop request; no control input: an error and the
//! quit), the relays (installed as the services' desktop app, `AppServices::install_parent`), the start
//! ([`crate::child::start_child`], then the READY line) and the WORKING reports. A start
//! that fails is logged ("CodeBot failed to start:") and the child quits. After `serve` the shell stops its core and
//! the process ends with code 0.
use crate::child::{Commands, Relays, Write, start_child};
use crate::control::{Output, open_control, read_control};
use crate::protocol::{ChildEnvironment, ChildVariables, child_environment, env, user_data_switch};
use codebot_app_services::{AppServices, LocalServerChild};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;

/// The data folder variable of the shell and the core (`migration::USER_DATA_ENV`, `app_config::user_data_from_env`).
pub const USER_DATA_ENV: &str = "CODEBOT_USER_DATA";
/// `singleInstanceExitMessage(null)`.
pub const TEXT_FOLDER_IN_USE: &str =
    "Another CodeBot uses this data folder. This start sends its request to that CodeBot and stops.";
/// How long the quit waits for the lines already written to reach the desktop app.
const OUTPUT_FLUSH: Duration = Duration::from_millis(500);

/// A local server child, before it runs.
#[derive(Debug)]
pub struct Child {
    environment: ChildEnvironment,
    user_data: PathBuf,
    system_timezone: String,
}

/// `path.resolve(folder)`: absolute, with `.` and `..` resolved by name.
pub fn resolve(folder: &str) -> PathBuf {
    let absolute = std::path::absolute(folder).unwrap_or_else(|_| PathBuf::from(folder));
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other.as_os_str()),
        }
    }
    resolved
}

/// Removes the five child variables and, for a child, prepares the environment. Call it first in `main`, while the
/// process has one thread. `None`: this process is no local server child (the normal app starts).
#[allow(unsafe_code)]
pub fn take_child() -> Option<Child> {
    let variables = ChildVariables::read(|name| std::env::var_os(name).map(|value| value.to_string_lossy().into_owned()));
    for name in env::ALL {
        // SAFETY: `main` calls this first, while the process has one thread: no other thread reads the environment.
        unsafe { std::env::remove_var(name) };
    }
    let arguments = std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned());
    let user_data = user_data_switch(arguments, cfg!(windows));
    let environment = child_environment(&variables, &user_data, cfg!(windows))?;
    let user_data = resolve(&user_data);
    // SAFETY: as above.
    unsafe { std::env::set_var(USER_DATA_ENV, &user_data) };
    let system_timezone = crate::timezone::apply_to_process(&user_data);
    Some(Child { environment, user_data, system_timezone })
}

/// The pipes of [`Child::serve_with`]: the control input, the line output and the relays that write to it.
pub struct Io {
    pub input: Box<dyn Read + Send>,
    pub output: Output,
    pub relays: Relays,
}

impl Child {
    /// A child with these values (tests and the probe; the app uses [`take_child`]).
    pub fn new(environment: ChildEnvironment, user_data: PathBuf, system_timezone: String) -> Self {
        Self { environment, user_data, system_timezone }
    }

    /// The child's data folder (`app.getPath("userData")`): its log goes to `logs` in it.
    pub fn user_data(&self) -> &Path {
        &self.user_data
    }

    /// The agent root, server name, owner secret and runtime root from the desktop app.
    pub fn environment(&self) -> &ChildEnvironment {
        &self.environment
    }

    /// The settings of the child for the channel groups (`ServicesConfig::with_local_server_child`).
    pub fn local_server(&self) -> LocalServerChild {
        LocalServerChild {
            agent_root: PathBuf::from(&self.environment.agent_root),
            server_name: self.environment.server_name.clone(),
            runtime_root: self.environment.runtime_root.as_ref().map(PathBuf::from),
        }
    }

    /// The system time zone (before the server time zone was applied).
    pub fn system_timezone(&self) -> &str {
        &self.system_timezone
    }

    /// `requestSingleInstanceLock` for the data folder: the lock file of the app (`codebot_migrate::engine`), held
    /// until the returned file is dropped. `None` when another process holds it (logged); the child then ends with
    /// code 0.
    pub fn hold_folder(&self) -> Option<std::fs::File> {
        match codebot_migrate::engine::hold_app_lock(&self.user_data) {
            Ok(lock) => Some(lock),
            Err(_) if codebot_migrate::engine::app_is_running(&self.user_data) => {
                tracing::warn!("{TEXT_FOLDER_IN_USE}");
                None
            }
            Err(error) => {
                tracing::error!(%error, "CodeBot failed to start:");
                None
            }
        }
    }

    /// Runs the child with the core's services on the core's runtime until the desktop app stops it, then gives the
    /// exit code (0). Blocks the calling thread (not a runtime thread).
    pub fn serve(self, runtime: &Handle, services: AppServices) -> i32 {
        let input = match open_control() {
            Ok(input) => input,
            Err(error) => {
                tracing::error!(%error, "The local server has no control pipe from the desktop app:");
                return 0;
            }
        };
        let output = match Output::stdout() {
            Ok(output) => output,
            Err(error) => {
                tracing::error!(%error, "CodeBot failed to start:");
                return 0;
            }
        };
        let write = writer(&output);
        let relays = Relays::new(&write);
        self.serve_with(runtime, services, Io { input, output, relays })
    }

    /// [`Child::serve`] on other pipes (the probe of the parity tests).
    pub fn serve_with(self, runtime: &Handle, services: AppServices, io: Io) -> i32 {
        let Io { input, output, relays } = io;
        let write = writer(&output);
        // The desktop app of the services (marketplace reads, connect starts, the members of the host).
        services.install_parent(Arc::new(relays.clone()));
        runtime.block_on(async move {
            let stop = CancellationToken::new();
            // The stop signals first (Electron: `process.once("SIGTERM" | "SIGINT" | "SIGHUP", quitAfterSignal)`).
            match codebot_bridge::runtime::StopSignals::listen() {
                Ok(mut signals) => {
                    let stop = stop.clone();
                    tokio::spawn(async move {
                        let signal = signals.recv().await;
                        tracing::info!(signal, "The local server got a stop signal.");
                        stop.cancel();
                    });
                }
                Err(error) => tracing::warn!(%error, "The local server cannot catch stop signals."),
            }
            let commands = Commands::default();
            let deliver = commands.clone();
            if let Err(error) = read_control(input, move |line| deliver.deliver(line), stop.clone()) {
                tracing::error!(%error, "The local server has no control pipe from the desktop app:");
                return;
            }
            let started = tokio::select! {
                started = start_child(&services, &self.environment, &relays, &commands, &write) => Some(started),
                () = stop.cancelled() => None,
            };
            match started {
                Some(Ok(_)) => {
                    let reports = Arc::clone(&write);
                    let _reports = crate::working::report_working_agents(&services, Handle::current(), move |line| {
                        reports(line);
                    });
                    stop.cancelled().await;
                }
                Some(Err(error)) => tracing::error!(%error, "CodeBot failed to start:"),
                None => {}
            }
        });
        output.flush(OUTPUT_FLUSH);
        0
    }
}

fn writer(output: &Output) -> Write {
    let output = output.clone();
    Arc::new(move |line| output.write(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_is_absolute_and_resolves_dots() {
        let resolved = resolve("a/./b/../c");
        assert!(resolved.is_absolute());
        assert!(resolved.ends_with("a/c"));
        #[cfg(unix)]
        assert_eq!(resolve("/srv/x/../y/"), PathBuf::from("/srv/y"));
    }
}
