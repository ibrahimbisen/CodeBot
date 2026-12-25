//! The leftover limits (`src/main/leftover-limits/`) and their five app channels (`leftover-handlers.ts`): each person
//! sees how much of each provider account's limits is left before it resets, gets a reminder when a limit would reset
//! unused, and can keep jobs that start on such a limit. A call for another server goes to its team API
//! (`leftover-limits-v1`).
pub mod contract;
pub mod host;
pub mod model;
pub mod service;
pub mod store;

use std::sync::Arc;

use codebot_app_services::servers::LOCAL_SERVER_ID;
use codebot_app_services::{AppServices, RemoteRequestInit, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};

use self::host::LeftoverHost;
use self::service::Viewer;
use crate::agent_text::text;
use crate::error::{ChannelError, Outcome};
use crate::scope;

/// The channels of `IPC_ENDPOINTS.leftover`.
pub const METHODS: &[&str] =
    &["leftover:overview", "leftover:save-settings", "leftover:add-job", "leftover:remove-job", "leftover:start-job"];

/// `LEFTOVER_LIMITS_CAPABILITY`.
pub const CAPABILITY: &str = "leftover-limits-v1";

/// `LEFTOVER_LIMITS_ROUTES`.
fn route(method: &str) -> &'static str {
    match method {
        "leftover:save-settings" => "/v1/leftover-limits/settings",
        "leftover:add-job" => "/v1/leftover-limits/jobs/add",
        "leftover:remove-job" => "/v1/leftover-limits/jobs/remove",
        "leftover:start-job" => "/v1/leftover-limits/jobs/start",
        _ => "/v1/leftover-limits",
    }
}

/// A failure of a shared service as the renderer sees it (its message and reference).
pub fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

/// Registers the channels of [`METHODS`] (`leftoverIpcHandlers`).
pub fn register(registry: &mut Registry, host: &Arc<LeftoverHost>, services: &AppServices) {
    for method in METHODS {
        let (host, services) = (Arc::clone(host), services.clone());
        registry.register(method, move |request| {
            let (host, services) = (Arc::clone(&host), services.clone());
            async move { call(&host, &services, &request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}

/// The decoded payload of a channel.
pub enum Input {
    Overview,
    Settings(Value),
    AddJob { prompt: String, agent_id: String },
    RemoveJob(String),
    StartJob(String),
}

impl Input {
    /// The checked input of the channel `method`.
    pub fn of(method: &str, payload: Option<&Value>) -> Outcome<Self> {
        Ok(match method {
            "leftover:overview" => Self::Overview,
            "leftover:save-settings" => Self::Settings(contract::parse_settings(payload)?),
            "leftover:add-job" => {
                let (prompt, agent_id) = contract::parse_add_job(payload)?;
                Self::AddJob { prompt, agent_id }
            }
            "leftover:remove-job" => Self::RemoveJob(contract::parse_job_input(payload)?),
            "leftover:start-job" => Self::StartJob(contract::parse_job_input(payload)?),
            _ => return Err(ChannelError::plain(format!("Unknown leftover channel {method}."))),
        })
    }

    fn body(&self) -> Value {
        match self {
            Self::Overview => json!({}),
            Self::Settings(settings) => settings.clone(),
            Self::AddJob { prompt, agent_id } => json!({ "prompt": prompt, "agentId": agent_id }),
            Self::RemoveJob(job_id) | Self::StartJob(job_id) => json!({ "jobId": job_id }),
        }
    }
}

/// One leftover channel call, as `leftoverIpcHandlers` answers it.
pub async fn call(host: &Arc<LeftoverHost>, services: &AppServices, method: &str, params: Value) -> Outcome<Value> {
    let (server_id, payload) = scope::parse(&params)?;
    let input = Input::of(method, payload)?;
    if server_id != LOCAL_SERVER_ID {
        let servers = services.servers();
        if !servers.supports_capability(server_id, CAPABILITY).await {
            return Err(ChannelError::plain(text("error.team.leftoverUnsupported")));
        }
        return servers
            .request_decoded(server_id, route(method), RemoteRequestInit::post(input.body()), contract::decode_overview)
            .await
            .map_err(service_error);
    }
    run(host, &host.local_viewer(), input).await
}

/// A checked call on the leftover limits of this computer, as `viewer` sees them.
pub async fn run(host: &Arc<LeftoverHost>, viewer: &Viewer, input: Input) -> Outcome<Value> {
    let service = host.service();
    match input {
        Input::Overview => Ok(service.overview(viewer).await),
        Input::Settings(settings) => service.save_settings(viewer, settings).await,
        Input::AddJob { prompt, agent_id } => service.add_job(viewer, &prompt, &agent_id).await,
        Input::RemoveJob(job_id) => service.remove_job(viewer, &job_id).await,
        Input::StartJob(job_id) => service.start_job(viewer, &job_id).await,
    }
}
