//! `route-host-admin.ts` (`routeHostAdmin`): the server name and logo of the host (`admin.identity`, which
//! `host-service.ts` always passes: `updateIdentity` of the host service).
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::require_admin;
use serde_json::{Map, Value, json};

use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// `HOST_ADMIN_CAPABILITY`.
pub const CAPABILITY: &str = "host-admin-v1";
/// `HOST_ADMIN_ROUTES.identity`.
pub const ROUTE: &str = "/v1/admin/host/identity";
/// `HOST_APPEARANCE_CAPABILITY`, `HOST_APPEARANCE_ROUTES.appearance` (`route-host-appearance.ts`): the same
/// `admin.identity`, with only the appearance.
pub const APPEARANCE_CAPABILITY: &str = "host-appearance-v1";
pub const APPEARANCE_ROUTE: &str = "/v1/admin/host/appearance";

/// `admin.identity` of the app.
pub trait TeamApiHostIdentity: Send + Sync {
    /// `updateIdentity(parseHostIdentity(input))`: `input` is the IPC shape (`serverName`, `logo: { mimeType, bytes }`
    /// with the bytes as `{ "$bytes": base64 }`). A refused input is [`ServiceFailure::Input`].
    fn update_identity(&self, input: Value) -> BoxFuture<'_, Result<(), ServiceFailure>>;
}

/// `parsedIdentity(body)`: the name and the logo of the body (not its appearance), the logo's base64 `data` as bytes.
fn identity_input(body: &Map<String, Value>) -> Value {
    let mut input = Map::new();
    if let Some(name) = body.get("serverName") {
        input.insert("serverName".into(), name.clone());
    }
    if let Some(logo) = body.get("logo") {
        let converted = match logo {
            Value::Object(fields) if fields.get("data").is_some_and(Value::is_string) => {
                // `new Uint8Array(Buffer.from(logo.data, "base64"))`: the bytes go on as the IPC byte value.
                let data = fields.get("data").and_then(Value::as_str).unwrap_or_default();
                json!({
                    "mimeType": fields.get("mimeType").cloned().unwrap_or(Value::Null),
                    "bytes": { "$bytes": lenient_base64(data) },
                })
            }
            other => other.clone(),
        };
        input.insert("logo".into(), converted);
    }
    Value::Object(input)
}

/// `Buffer.from(text, "base64")` keeps the valid characters and stops at the first padding; written back as
/// standard base64 so the IPC decoder reads the same bytes.
fn lenient_base64(text: &str) -> String {
    use base64::Engine;
    let mut clean: String = text
        .chars()
        .map(|ch| match ch {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .take_while(|ch| *ch != '=')
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '+' || *ch == '/')
        .collect();
    // A last group of one character carries no byte (Node drops it).
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    let bytes = base64::engine::general_purpose::STANDARD_NO_PAD.decode(&clean).unwrap_or_default();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// `routeHostAdmin(context, admin)`.
pub async fn route_host_identity(
    request: &RouteRequest<'_>,
    identity: Option<&Arc<dyn TeamApiHostIdentity>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || (request.path != ROUTE && request.path != APPEARANCE_ROUTE) {
        return Ok(None);
    }
    let appearance = request.path == APPEARANCE_ROUTE;
    let capability = if appearance { APPEARANCE_CAPABILITY } else { CAPABILITY };
    let Some(identity) = identity.filter(|_| request.has(capability)) else {
        return Err(HttpError::new(400, text("error.team.hostIdentityUnsupported")));
    };
    require_admin(request.member)?;
    let body = request.body()?;
    let input = if appearance {
        // `parsedAppearance(body.appearance)`: `null` clears it; the app parser refuses a shape that is not valid.
        match body.get("appearance") {
            Some(value) => json!({ "appearance": value }),
            None => return Err(HttpError::new(400, "Invalid server appearance.")),
        }
    } else {
        identity_input(&body)
    };
    match identity.update_identity(input).await {
        Ok(()) => Ok(Some(RouteAnswer::Json(200, json!({})))),
        Err(ServiceFailure::Input(message)) => Err(HttpError::new(400, message)),
        // `catch (error) { if (error instanceof Error) throw new HttpError(409, error.message) }`.
        Err(ServiceFailure::Failed(message) | ServiceFailure::Conflict(message)) => Err(HttpError::new(409, message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_reads_base64_leniently() {
        assert_eq!(lenient_base64("aGk="), "aGk=");
        assert_eq!(lenient_base64("aGk"), "aGk=");
        assert_eq!(lenient_base64("a G k"), "aGk=");
        assert_eq!(lenient_base64("aGk=junk"), "aGk=");
        assert_eq!(lenient_base64("a"), "");
    }
}
