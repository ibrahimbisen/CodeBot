use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::require_admin;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::{Param, text, text_with};

pub const SIGN_OUT_CAPABILITY: &str = "provider-sign-out-v1";
pub const USAGE_RESET_CAPABILITY: &str = "provider-usage-reset-v1";
pub const USE_CAPABILITY: &str = "provider-use-v1";
pub const ENVIRONMENT_CAPABILITY: &str = "provider-environment-v1";
pub const INSTANCES_CAPABILITY: &str = "provider-instances-v1";
pub const DETECTION_CAPABILITY: &str = "provider-detection-v1";
const MANY_ACCOUNTS_CAPABILITY: &str = "provider-many-accounts-v1";
const FROZEN_ACCOUNTS_LIMIT: usize = 10;
const USE_LIMIT: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderOp {
    SignOut,
    UsageResets,
    ResetUsage,
    Status,
    SetOn,
    Environment,
    SetEnvironment,
    Instance,
    SetInstance,
    DetectionSettings,
    SetDetectionSettings,
    ScanModelServers,
    ScanAgents,
    DiscoverModels,
}

impl ProviderOp {
    fn capability(self) -> &'static str {
        match self {
            Self::SignOut => SIGN_OUT_CAPABILITY,
            Self::UsageResets | Self::ResetUsage => USAGE_RESET_CAPABILITY,
            Self::Status | Self::SetOn => USE_CAPABILITY,
            Self::Environment | Self::SetEnvironment => ENVIRONMENT_CAPABILITY,
            Self::Instance | Self::SetInstance => INSTANCES_CAPABILITY,
            _ => DETECTION_CAPABILITY,
        }
    }

    fn unsupported(self) -> &'static str {
        match self.capability() {
            USE_CAPABILITY => "error.team.providerUseUnsupported",
            ENVIRONMENT_CAPABILITY => "error.team.providerEnvironmentUnsupported",
            INSTANCES_CAPABILITY => "error.team.providerInstancesUnsupported",
            DETECTION_CAPABILITY => "error.team.providerDetectionUnsupported",
            _ => "error.team.providersUnsupported",
        }
    }

    fn of(path: &str) -> Option<Self> {
        Some(match path {
            "/v1/admin/providers/sign-out" => Self::SignOut,
            "/v1/admin/providers/usage-reset/list" => Self::UsageResets,
            "/v1/admin/providers/usage-reset/consume" => Self::ResetUsage,
            "/v1/admin/provider-use/list" => Self::Status,
            "/v1/admin/provider-use/set" => Self::SetOn,
            "/v1/admin/host/provider-environment" => Self::Environment,
            "/v1/admin/host/provider-environment/update" => Self::SetEnvironment,
            "/v1/admin/host/provider-instance" => Self::Instance,
            "/v1/admin/host/provider-instance/update" => Self::SetInstance,
            "/v1/admin/provider-detection/settings" => Self::DetectionSettings,
            "/v1/admin/provider-detection/settings/update" => Self::SetDetectionSettings,
            "/v1/admin/provider-detection/scan-model-servers" => Self::ScanModelServers,
            "/v1/admin/provider-detection/scan-agents" => Self::ScanAgents,
            "/v1/admin/provider-detection/discover-models" => Self::DiscoverModels,
            _ => return None,
        })
    }
}

pub const CAPABILITIES: &[&str] = &[
    SIGN_OUT_CAPABILITY,
    USAGE_RESET_CAPABILITY,
    USE_CAPABILITY,
    ENVIRONMENT_CAPABILITY,
    INSTANCES_CAPABILITY,
    DETECTION_CAPABILITY,
];

pub trait TeamProviderSettings: Send + Sync {
    fn run(&self, op: ProviderOp, body: Value) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
}

fn failed(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => other.into_http_unhandled(),
    }
}

fn off_providers(status: &Value) -> Value {
    let off: Vec<Value> = status
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|provider| provider.get("off") == Some(&Value::Bool(true)))
        .filter_map(|provider| provider.get("id").cloned())
        .take(USE_LIMIT)
        .collect();
    json!({ "off": off })
}

fn require_accounts_fit(request: &RouteRequest<'_>, count: usize) -> Result<(), HttpError> {
    if count > FROZEN_ACCOUNTS_LIMIT && !request.has(MANY_ACCOUNTS_CAPABILITY) {
        let limit = Param::from(FROZEN_ACCOUNTS_LIMIT);
        return Err(HttpError::new(409, text_with("error.team.providerAccountListNeedsUpdate", &[("limit", limit)])));
    }
    Ok(())
}

fn wrapped(answer: Value, key: &str) -> Value {
    if answer.get(key).is_some() {
        return answer;
    }
    let mut wrapped = serde_json::Map::new();
    wrapped.insert(key.to_string(), answer);
    Value::Object(wrapped)
}

pub async fn route_provider_settings(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamProviderSettings>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(op) = ProviderOp::of(request.path) else { return Ok(None) };
    let Some(port) = port.filter(|_| request.has(op.capability())) else {
        return Err(HttpError::new(400, text(op.unsupported())));
    };
    require_admin(request)?;
    let body = Value::Object(request.body()?);
    let field = |name: &str| body.get(name).cloned().unwrap_or(Value::Null);
    let answer = match op {
        ProviderOp::SignOut => {
            port.run(op, field("provider")).await.map_err(failed)?;
            json!({})
        }
        ProviderOp::UsageResets => {
            let accounts = port.run(op, field("provider")).await.map_err(failed)?;
            require_accounts_fit(request, accounts.as_array().map_or(0, Vec::len))?;
            json!({ "accounts": accounts })
        }
        ProviderOp::ResetUsage => json!({ "outcome": port.run(op, body).await.map_err(failed)? }),
        ProviderOp::Status => off_providers(&port.run(op, Value::Null).await.map_err(failed)?),
        ProviderOp::SetOn => {
            let status = port.run(op, body).await.map_err(|failure| match failure {
                ServiceFailure::Input(_) => HttpError::new(400, text("error.team.providerUseInvalid")),
                other => other.into_http_unhandled(),
            })?;
            off_providers(&status)
        }
        ProviderOp::ScanModelServers => wrapped(port.run(op, Value::Null).await.map_err(failed)?, "servers"),
        ProviderOp::ScanAgents => wrapped(port.run(op, Value::Null).await.map_err(failed)?, "agents"),
        ProviderOp::DetectionSettings => port.run(op, Value::Null).await.map_err(failed)?,
        _ => port.run(op, body).await.map_err(failed)?,
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}
