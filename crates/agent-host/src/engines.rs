//! The runtime engines of the host: `codebot_runtime::host_ports::engines::Engines` (the turn loop, the drain
//! scheduler, boot recovery, the thread lifecycle and the tool router), with each port call answered in process by
//! the host's [`crate::ports::AgentPorts`] (`HostLink::attach_native`). There is no TypeScript side.
//!
//! - The engines start at their first use ([`crate::host::AgentHost::engines`]), on the tokio runtime that made the
//!   host (the app's runtime): their timer pumps run there, and their requests run their ported code on its blocking
//!   threads. A port call goes from that thread to the agent thread and waits for the answer.
//! - The data ports (`store.database.*` reads) are not read from the database by the engines here
//!   (`DataPorts::none`): the host answers them on the agent thread, in the order of its other database work, as the
//!   TypeScript store answered them.
//! - A request: [`HostEngines::call`] with the `runtime:` method and its params, as the TypeScript side sent them.
//!
//! Owner: RT-WIRE3.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use codebot_runtime::host_ports::HostLink;
use codebot_runtime::host_ports::data::DataPorts;
use codebot_runtime::host_ports::engines::{EngineError, Engines, INTERNAL};
use codebot_runtime::service::RuntimeService;
use serde_json::Value;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use tokio::runtime::Handle;

/// The engines of one host, made at their first use.
pub struct HostEngines {
    runtime: Option<Handle>,
    engines: OnceLock<Arc<Engines>>,
    /// Makes the engines once when two threads ask at the same time.
    making: Mutex<()>,
}

/// The text when the host was made outside a tokio runtime (the engines have no runtime for their timers).
const NO_RUNTIME: &str = "The agent engines have no runtime.";

impl HostEngines {
    /// Keeps the runtime of the caller (the app's runtime when the core makes the host).
    pub fn new() -> Self {
        Self { runtime: Handle::try_current().ok(), engines: OnceLock::new(), making: Mutex::new(()) }
    }

    /// The engines of `host`, made at the first call.
    pub fn get(&self, host: &Arc<AgentHost>) -> AgentResult<Arc<Engines>> {
        if let Some(engines) = self.engines.get() {
            return Ok(Arc::clone(engines));
        }
        let _making = self.making.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(engines) = self.engines.get() {
            return Ok(Arc::clone(engines));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| AgentError::new(NO_RUNTIME))?;
        let _entered = runtime.enter();
        let link = Arc::new(HostLink::default());
        link.attach_native(host.native_host());
        let engines =
            Arc::new(Engines::with_data(Arc::new(RuntimeService::new()), link, Arc::new(DataPorts::none())));
        let _ = self.engines.set(Arc::clone(&engines));
        Ok(engines)
    }

    /// The engines when they were made (no new ones).
    pub fn started(&self) -> Option<Arc<Engines>> {
        self.engines.get().cloned()
    }

    /// One engine request (`runtime:turns.handleNotification`, ...). It runs on the engines' runtime, so the caller (the
    /// agent thread) only waits for its reply.
    pub async fn call(&self, host: &Arc<AgentHost>, method: &str, params: Value) -> Result<Value, EngineError> {
        let engines = self.get(host).map_err(|error| internal(error.message))?;
        // `rust.plan.*` (`runtime:planContinuation.*`): the plan chains live in the engines' `RuntimeService`, the one
        // whose state the turn engine's native `planContinuation.*` ports read; the engine router has no such group.
        if method.starts_with(PLAN_CONTINUATION) {
            return engines
                .service()
                .call(method, &params)
                .map_err(|error| EngineError { code: error.code, message: error.message });
        }
        let runtime = self.runtime.clone().ok_or_else(|| internal(NO_RUNTIME))?;
        let method = method.to_string();
        ended(runtime.spawn(async move { engines.call(&method, params).await }).await)
    }

    /// `runtime:drain.<name>` for the drain queue: this waits until the request has the engine
    /// ([`Engines::start_drain`]), and the future that it gives ends with the request.
    pub async fn start_drain(
        &self,
        host: &Arc<AgentHost>,
        name: &'static str,
        params: Value,
    ) -> Result<impl Future<Output = Result<Value, EngineError>> + Send + use<>, EngineError> {
        let engines = self.get(host).map_err(|error| internal(error.message))?;
        let runtime = self.runtime.clone().ok_or_else(|| internal(NO_RUNTIME))?;
        let running = ended(runtime.spawn(async move { engines.start_drain(name, params).await }).await)?;
        Ok(async move { ended(running.await) })
    }
}

/// The result of a request that ran on the engines' runtime.
fn ended<T>(result: Result<Result<T, EngineError>, tokio::task::JoinError>) -> Result<T, EngineError> {
    result.unwrap_or_else(|error| Err(internal(error.to_string())))
}

/// The method prefix of the plan chains (`rust.plan.*` of TypeScript).
const PLAN_CONTINUATION: &str = "runtime:planContinuation.";

fn internal(message: impl Into<String>) -> EngineError {
    EngineError { code: INTERNAL, message: message.into() }
}

impl Default for HostEngines {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{AgentHostConfig, HostHooks};
    use codebot_app_services::AppServices;
    use codebot_db::endpoints::MainDb;
    use serde_json::json;

    fn host() -> Arc<AgentHost> {
        let folder = std::env::temp_dir().join(format!("codebot-engines-{}", uuid::Uuid::new_v4()));
        AgentHost::with_hooks(
            AgentHostConfig {
                user_data: folder.clone(),
                home: folder,
                app_version: "0.0.0".into(),
                db: Arc::new(MainDb::new(None)),
                services: AppServices::default(),
            },
            HostHooks::default(),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn engine_requests_reach_the_host_ports_in_process() {
        let host = host();
        host.ports().answer("turns", "x.y", |_| Ok(json!("answered")));
        let engines = host.engines().unwrap();
        assert!(Arc::ptr_eq(&engines, &host.engines().unwrap()), "one engines instance per host");
        let status = host.engine_call("runtime:host.status", json!({})).await.unwrap();
        assert_eq!(status["attached"], json!(true), "{status}");
        let missing = host.engine_call("runtime:nothing.here", json!({})).await.unwrap_err();
        assert_eq!(missing.message, "No such method: runtime:nothing.here");
    }
}
