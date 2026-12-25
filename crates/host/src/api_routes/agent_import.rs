//! The agents that a person brings from another app (`route-agent-import.ts`): the other computer sends the export as a
//! whole or in parts, shows what is in it, and names the agents and the channels to make here.
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::{path_identifier, string_field};
use codebot_team::store::MemberSummary;
use serde_json::{Value, json};

use super::{RouteAnswer, RouteRequest, RouteServices, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

const WHOLE: &str = "agent-import-v1";
const IN_PARTS: &str = "agent-import-v2";
pub const CAPABILITIES: &[&str] = &[WHOLE, IN_PARTS];
const STAGE_ROUTE: &str = "/v1/agent-import/stage";
const APPLY_ROUTE: &str = "/v1/agent-import/apply";
const DISCARD_ROUTE: &str = "/v1/agent-import/discard";
const OPEN_ROUTE: &str = "/v1/agent-import/v2/open";
const CHUNK_ROUTE: &str = "/v1/agent-import/v2/chunk";
const STAGE_PARTS_ROUTE: &str = "/v1/agent-import/v2/stage";

/// The import of the app. An export belongs to the member who sent it (`owner`).
pub trait TeamAgentImport: Send + Sync {
    fn stage<'a>(&'a self, zip: &'a [u8], owner: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn open<'a>(&'a self, size: u64, owner: &'a str) -> BoxFuture<'a, Result<String, ServiceFailure>>;
    /// Writes a part of an export at `offset`: the bytes that are here now.
    fn write<'a>(
        &'a self,
        upload_id: &'a str,
        offset: u64,
        part: &'a [u8],
        owner: &'a str,
    ) -> BoxFuture<'a, Result<u64, ServiceFailure>>;
    fn stage_parts<'a>(&'a self, upload_id: &'a str, owner: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// Makes the chosen agents and channels in the name of the member.
    fn apply<'a>(&'a self, input: Value, member: &'a MemberSummary) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn discard(&self, token: &str, owner: &str);
}

/// The new agents of an import as the other computer reads them: `{ agentId, name }`.
pub(super) fn with_new_agents(mut result: Value) -> Value {
    let agents = result["agents"].as_array().into_iter().flatten();
    result["agents"] = agents.map(|agent| json!({ "agentId": agent["id"], "name": agent["name"] })).collect();
    result
}

/// The routes; `None` when no route matches.
pub async fn route_agent_import(
    request: &RouteRequest<'_>,
    import: Option<&Arc<dyn TeamAgentImport>>,
    routes: &RouteServices,
) -> Result<Option<RouteAnswer>, HttpError> {
    let capability = match request.path {
        STAGE_ROUTE | APPLY_ROUTE | DISCARD_ROUTE => WHOLE,
        OPEN_ROUTE | CHUNK_ROUTE | STAGE_PARTS_ROUTE => IN_PARTS,
        _ => return Ok(None),
    };
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(import) = import.filter(|_| request.has(capability)) else {
        return Err(HttpError::new(400, text("error.team.agentImportUnsupported")));
    };
    let owner = request.member.id.as_str();
    let refused = |status: u16| move |failure: ServiceFailure| failure.own_text(status);
    let named = |field: &str| string_field(&request.body()?, field, false, 128);
    let answer = match request.path {
        STAGE_ROUTE => {
            let zip = request.raw_body().ok_or_else(|| HttpError::new(413, text("error.import.remoteZipTooLarge")))?;
            import.stage(zip, owner).await.map_err(refused(400))?
        }
        OPEN_ROUTE => {
            let size = request.body()?.get("size").and_then(Value::as_u64);
            let size = size.ok_or_else(|| HttpError::new(400, "size is invalid."))?;
            json!({ "uploadId": import.open(size, owner).await.map_err(refused(400))? })
        }
        CHUNK_ROUTE => {
            let query = |name: &str| request.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
            let offset = query("offset").filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()));
            let offset = offset.and_then(|text| text.parse().ok()).ok_or_else(|| HttpError::new(400, "offset is invalid."))?;
            let upload_id = path_identifier(query("upload").unwrap_or_default(), "upload")?;
            let part = request.raw_body().ok_or_else(|| HttpError::new(413, text("error.team.requestFailed")))?;
            json!({ "received": import.write(&upload_id, offset, part, owner).await.map_err(refused(409))? })
        }
        STAGE_PARTS_ROUTE => import.stage_parts(&named("uploadId")?, owner).await.map_err(refused(400))?,
        DISCARD_ROUTE => {
            import.discard(&named("token")?, owner);
            json!({})
        }
        _ => {
            let input = Value::Object(request.body()?);
            let result = import.apply(input, request.member).await.map_err(refused(409))?;
            let ids: Vec<String> = result["agents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|agent| agent["id"].as_str().map(str::to_owned))
                .collect();
            routes.claim_agents(owner, &ids);
            with_new_agents(result)
        }
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}
