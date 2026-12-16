//! The Velm routes for the phone (`velm-v1`). They only read: the state of Velm on this computer, the list of its
//! boards, and a picture of one board. The answers hold no token, no port and no file path. Owners and admins only,
//! as the Live Pages: the Velm boards belong to the person who runs the computer.
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::Value;

use super::agent_view::require_admin;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;

pub const CAPABILITY: &str = "velm-v1";

/// The Velm of the host.
pub trait TeamVelm: Send + Sync {
    /// `velm:status`: `{ state: "disabled" | "stopped" | "starting" | "running" | "failed", message }`.
    fn status(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `velm:boards`: `{ state, boards, spaces }`. The boards are empty when Velm does not run. This never starts Velm.
    fn boards(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `velm:board`: never starts Velm. `{ kind: "image", mime, base64 }`, or `{ kind: "empty" }` for a board with no items.
    fn board<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
}

fn unsupported() -> HttpError {
    HttpError::new(400, "This computer does not serve Velm.".to_string())
}

fn failure(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) | ServiceFailure::Conflict(message) => HttpError::new(400, message),
        other => other.into_http_unhandled(),
    }
}

/// A board id is one path piece: not empty, not `.` or `..`, no `/` or `\\`, no control character.
fn valid_board_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 1024
        && id != "."
        && id != ".."
        && !id.chars().any(|c| c.is_control() || c == '/' || c == '\\')
}

pub async fn route_velm(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamVelm>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || !request.path.starts_with("/v1/velm/") {
        return Ok(None);
    }
    let op = &request.path["/v1/velm/".len()..];
    if !matches!(op, "status" | "boards" | "board") {
        return Ok(None);
    }
    let Some(port) = port.filter(|_| request.has(CAPABILITY)) else { return Err(unsupported()) };
    require_admin(request)?;
    let answer = match op {
        "status" => port.status().await,
        "boards" => port.boards().await,
        _ => {
            let body = Value::Object(request.body()?);
            match body.get("id").and_then(Value::as_str).filter(|id| valid_board_id(id)) {
                Some(id) => port.board(id).await,
                None => Err(ServiceFailure::Input("id is required.".to_string())),
            }
        }
    }
    .map_err(failure)?;
    Ok(Some(RouteAnswer::Json(200, answer)))
}

#[cfg(test)]
mod tests {
    use super::valid_board_id;

    #[test]
    fn a_board_id_is_one_safe_path_piece() {
        for good in ["abc", "a-b_c.d", "..a", "a..", "board 1"] {
            assert!(valid_board_id(good), "{good}");
        }
        for bad in ["", ".", "..", "a/b", "../x", "/", "a\\b", "a\nb", "a\u{0}b"] {
            assert!(!valid_board_id(bad), "{bad:?}");
        }
        assert!(!valid_board_id(&"a".repeat(1025)));
    }
}
