//! Agents and settings that go to another computer or come from it (`route-instance-transfer.ts`,
//! `route-instance-transfer-chunks.ts`). The owner and the admins see what is here, take a transfer file or send one, as a
//! whole or in parts, and import what they choose of it.
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::string_field;
use codebot_team::server::HttpResponse;
use codebot_team::store::MemberSummary;
use serde_json::{Value, json};

use super::agent_import::with_new_agents;
use super::agent_view::require_admin;
use super::agents::file_headers;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

const WHOLE: &str = "instance-transfer-v1";
const IN_PARTS: &str = "instance-transfer-chunks-v1";
const FULL_COPY: &str = "instance-transfer-full-copy-v1";
pub const CAPABILITIES: &[&str] = &[WHOLE, IN_PARTS, FULL_COPY];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Summary,
    Export,
    Stage,
    Apply,
    Discard,
    BeginUpload,
    WritePart,
    FinishUpload,
    AbortUpload,
    BeginExport,
    ReadPart,
    FinishExport,
}

const ROUTES: &[(&str, &str, Action)] = &[
    ("/v1/instance-transfer/summary", WHOLE, Action::Summary),
    ("/v1/instance-transfer/export", WHOLE, Action::Export),
    ("/v1/instance-transfer/stage", WHOLE, Action::Stage),
    ("/v1/instance-transfer/apply", WHOLE, Action::Apply),
    ("/v1/instance-transfer/discard", WHOLE, Action::Discard),
    ("/v1/instance-transfer-chunks/upload/begin", IN_PARTS, Action::BeginUpload),
    ("/v1/instance-transfer-chunks/upload/chunk", IN_PARTS, Action::WritePart),
    ("/v1/instance-transfer-chunks/upload/finish", IN_PARTS, Action::FinishUpload),
    ("/v1/instance-transfer-chunks/upload/abort", IN_PARTS, Action::AbortUpload),
    ("/v1/instance-transfer-chunks/export/begin", IN_PARTS, Action::BeginExport),
    ("/v1/instance-transfer-chunks/export/chunk", IN_PARTS, Action::ReadPart),
    ("/v1/instance-transfer-chunks/export/done", IN_PARTS, Action::FinishExport),
    ("/v1/instance-transfer-full-copy/export/begin", FULL_COPY, Action::BeginExport),
    ("/v1/instance-transfer-full-copy/apply", FULL_COPY, Action::Apply),
];

/// What the owner or an admin asks for. A file belongs to the person who sent it or asked for it.
pub enum TransferCall {
    Summary,
    Export(Value),
    Stage(Vec<u8>),
    Apply { input: Value, timezone: Option<String> },
    Discard(String),
    BeginUpload { size: u64, sha256: String },
    WritePart { upload_id: String, index: u64, sha256: String, part: Vec<u8> },
    FinishUpload(String),
    AbortUpload(String),
    BeginExport(Value),
    ReadPart { export_id: String, index: u64 },
    FinishExport(String),
}

pub enum TransferAnswer {
    Value(Value),
    File(Vec<u8>),
}

/// The transfer of the app (`options.instanceTransfer`).
pub trait TeamInstanceTransfer: Send + Sync {
    fn call<'a>(
        &'a self,
        call: TransferCall,
        member: &'a MemberSummary,
    ) -> BoxFuture<'a, Result<TransferAnswer, ServiceFailure>>;
}

fn query(request: &RouteRequest<'_>, name: &str, valid: fn(&str) -> bool) -> Result<String, HttpError> {
    let value = request.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    value.filter(|value| valid(value)).ok_or_else(|| HttpError::new(400, format!("{name} is required.")))
}

fn call_of(request: &RouteRequest<'_>, action: Action, capability: &str) -> Result<TransferCall, HttpError> {
    let named = |field: &str| string_field(&request.body()?, field, false, 128);
    let count = |field: &str| Ok::<_, HttpError>(request.body()?.get(field).and_then(Value::as_u64));
    let bytes = |too_large: &str| request.raw_body().map(<[u8]>::to_vec).ok_or_else(|| HttpError::new(413, text(too_large)));
    Ok(match action {
        Action::Summary => TransferCall::Summary,
        Action::Export => TransferCall::Export(request.body()?.into()),
        Action::Stage => TransferCall::Stage(bytes("error.import.transferRemoteTooLarge")?),
        Action::Apply => {
            let mut input = request.body()?;
            if capability == WHOLE {
                input.remove("includeServerPreferences");
            }
            let timezone = input.remove("timezone").and_then(|zone| zone.as_str().map(str::to_owned));
            TransferCall::Apply { input: input.into(), timezone }
        }
        Action::Discard => TransferCall::Discard(named("token")?),
        Action::BeginUpload => TransferCall::BeginUpload {
            size: count("size")?.unwrap_or_default(),
            sha256: string_field(&request.body()?, "sha256", false, 64)?,
        },
        Action::WritePart => {
            let index = query(request, "index", |index| index.len() <= 4 && index.parse::<u16>().is_ok())?;
            TransferCall::WritePart {
                upload_id: query(request, "uploadId", |id| (1..=128).contains(&id.len()))?,
                index: index.parse().unwrap_or(u64::MAX),
                sha256: query(request, "sha256", |digest| digest.len() == 64)?,
                part: bytes("error.import.transferPartInvalid")?,
            }
        }
        Action::FinishUpload => TransferCall::FinishUpload(named("uploadId")?),
        Action::AbortUpload => TransferCall::AbortUpload(named("uploadId")?),
        Action::BeginExport => TransferCall::BeginExport(request.body()?.into()),
        Action::ReadPart => {
            TransferCall::ReadPart { export_id: named("exportId")?, index: count("index")?.unwrap_or(u64::MAX) }
        }
        Action::FinishExport => TransferCall::FinishExport(named("exportId")?),
    })
}

/// The routes; `None` when no route matches.
pub async fn route_instance_transfer(
    request: &RouteRequest<'_>,
    transfer: Option<&Arc<dyn TeamInstanceTransfer>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let route = ROUTES.iter().find(|(path, _, _)| *path == request.path && request.method == "POST");
    let Some(&(_, capability, action)) = route else { return Ok(None) };
    let Some(transfer) = transfer.filter(|_| request.has(capability)) else {
        return Err(HttpError::new(400, text("error.team.instanceTransferUnsupported")));
    };
    require_admin(request)?;
    let call = call_of(request, action, capability)?;
    let (mime_type, name) = match &call {
        TransferCall::ReadPart { index, .. } => ("application/octet-stream", format!("codebot-transfer-{index}.part")),
        _ => ("application/zip", "codebot-transfer.zip".to_owned()),
    };
    let status = if action == Action::Apply { 409 } else { 400 };
    let answer = transfer.call(call, request.member).await.map_err(|failure| failure.own_text(status))?;
    Ok(Some(match answer {
        TransferAnswer::File(body) => {
            let headers = file_headers(mime_type, body.len(), &name);
            RouteAnswer::Raw(HttpResponse { status: 200, headers, body, accept: None })
        }
        TransferAnswer::Value(result) if action == Action::Apply => RouteAnswer::Json(200, with_new_agents(result)),
        TransferAnswer::Value(Value::Null) => RouteAnswer::Json(200, json!({})),
        TransferAnswer::Value(value) => RouteAnswer::Json(200, value),
    }))
}
