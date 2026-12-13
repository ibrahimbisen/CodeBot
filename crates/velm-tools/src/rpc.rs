//! The core's registration (feature `host`), next to `codebot-velm-host`:
//!
//! ```ignore
//! let velm = codebot_velm_host::rpc::register(&mut registry);   // in Services::register_with
//! codebot_velm_tools::rpc::register(&mut registry, &velm);
//! ```
//!
//! Registers `velm:tools.list` and `velm:tools.call` (for the main process and the agent tool routers; never on a
//! renderer's allow-list) and installs the locator for the whole process: every tool call then reaches the velmd that
//! velm-host runs, read afresh for each call because a restart changes its port and its token. When velmd is not
//! running, the call asks velm-host to start it, as `velm:connect-info` does, and waits for it. The locator also gives
//! velmd's data folder (the tools write no file there) and shows a board in the app's Velm tab (`velm_open_board`,
//! through velm-host's `velm:open-board`, which sends the app `velm:open-requested`).

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_velm_host::{Connection, Problem, VelmHost};
use serde_json::json;

use crate::dispatch;
use crate::endpoint::{Endpoint, Locate, set_locator};

/// How long a tool waits for velm-host to start velmd (the host gives up on its own after 25 s).
const START_WAIT: Duration = Duration::from_secs(40);
/// How long a tool waits for velm-host to pass a board on to the app (it checks the board with velmd first).
const SHOW_WAIT: Duration = Duration::from_secs(40);

/// Registers the two methods and installs the locator. Call it inside the core's tokio runtime.
pub fn register(registry: &mut Registry, host: &Arc<VelmHost>) {
    install_locator(host, tokio::runtime::Handle::current());
    for method in dispatch::METHODS {
        registry.register(method, |call| async move {
            let (method, params) = (call.method, call.params);
            // The tools block (HTTP to velmd, picture downloads), so never on the runtime's own threads.
            tokio::task::spawn_blocking(move || dispatch::call(&method, &params))
                .await
                .map_err(|error| RpcError::internal(format!("A Velm tool stopped unexpectedly ({error}).")))?
                .map_err(|error| RpcError::new(error.code, error.message))
        });
    }
}

/// Lets the tools find velmd through `host`: the ready one, else the host starts it and the tool waits. For code that
/// runs the tools without the two methods (the runtime's tool router uses [`crate::tools::run`]).
pub fn install_locator(host: &Arc<VelmHost>, runtime: tokio::runtime::Handle) {
    set_locator(Arc::new(HostLocator { host: Arc::clone(host), runtime }));
}

struct HostLocator {
    host: Arc<VelmHost>,
    runtime: tokio::runtime::Handle,
}

impl Locate for HostLocator {
    fn locate(&self) -> Result<Endpoint, String> {
        let connection = match self.host.connection() {
            Some(connection) => connection,
            None => self.start()?,
        };
        Ok(Endpoint::new(connection.url(), Some(connection.token)))
    }

    fn data_dir(&self) -> Option<PathBuf> {
        self.host.snapshot().data_dir
    }

    fn show_board(&self, id: &str) -> Result<(), String> {
        let host = Arc::clone(&self.host);
        let params = json!({ "id": id });
        match self.wait(SHOW_WAIT, async move { host.call("velm:open-board", params).await }) {
            Some(Ok(_)) => Ok(()),
            Some(Err(problem)) => Err(not_shown(&problem)),
            None => Err("CodeBot did not answer in time, so the board may not be on screen. Ask the user to open it in the Velm tab.".into()),
        }
    }
}

impl HostLocator {
    /// Asks the host for velmd and waits for it.
    fn start(&self) -> Result<Connection, String> {
        let host = Arc::clone(&self.host);
        match self.wait(START_WAIT, async move { host.connect().await }) {
            Some(Ok(connection)) => Ok(connection),
            Some(Err(problem)) => Err(not_started(&problem)),
            None => Err("Velm did not start in time. Open Velm in CodeBot to see why, then try again.".into()),
        }
    }

    /// Runs `work` on the core's runtime and waits for it on this thread, which is a blocking one (the tools never run
    /// on the runtime's own threads). A channel rather than `block_on`, so a wrong caller waits instead of panicking.
    /// `None` when it did not finish within `limit`.
    fn wait<T: Send + 'static>(
        &self,
        limit: Duration,
        work: impl std::future::Future<Output = T> + Send + 'static,
    ) -> Option<T> {
        let (sender, receiver) = mpsc::channel();
        self.runtime.spawn(async move {
            let _ = sender.send(work.await);
        });
        receiver.recv_timeout(limit).ok()
    }
}

fn not_shown(problem: &Problem) -> String {
    format!(
        "CodeBot could not show the board ({}). Ask the user to open it in the Velm tab.",
        problem.message.trim().trim_end_matches('.')
    )
}

fn not_started(problem: &Problem) -> String {
    format!(
        "Velm could not be started ({}). Open Velm in CodeBot to see why, then try again.",
        problem.message.trim().trim_end_matches('.')
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_velm_host::Code;

    #[test]
    fn a_start_problem_reads_as_one_sentence() {
        let problem = Problem::new(Code::VelmdNotFound, "velmd was not found");
        assert_eq!(
            not_started(&problem),
            "Velm could not be started (velmd was not found). Open Velm in CodeBot to see why, then try again."
        );
        let problem = Problem::new(Code::VelmUnavailable, "Velm could not start.");
        assert!(not_started(&problem).starts_with("Velm could not be started (Velm could not start)."));
    }
}
