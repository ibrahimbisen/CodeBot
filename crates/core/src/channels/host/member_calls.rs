//! The channels that this computer runs for one member of its server: the leftover limits as the member sees them, the
//! customer list with the name of the member at each change, the agents that the member brings from another app, and the
//! agents and settings that an admin takes to another computer or brings from one.
use std::sync::Arc;

use codebot_app_catalog::error::ChannelError;
use codebot_app_catalog::import::service::Caller;
use codebot_app_catalog::import::{AgentImport, contract};
use codebot_app_catalog::{crm, leftover};
use codebot_host::api_routes::agent_import::TeamAgentImport;
use codebot_host::api_routes::instance_transfer::{TeamInstanceTransfer, TransferAnswer, TransferCall};
use codebot_host::api_routes::{ServiceFailure, js_slice};
use codebot_host::ports::BoxFuture;
use codebot_instance_transfer::handlers::InstanceTransferChannels;
use codebot_instance_transfer::inputs::{parse_apply_input, parse_export_input};
use codebot_team::auth::can_administer_server;
use codebot_team::store::MemberSummary;
use serde_json::{Value, json};

use crate::channels::Context;

/// `ACTOR_NAME_LIMIT`.
const NAME_LIMIT: usize = 200;

pub fn has(channel: &str) -> bool {
    leftover::METHODS.contains(&channel) || crm::METHODS.contains(&channel)
}

fn refused(error: ChannelError) -> ServiceFailure {
    ServiceFailure::Input(error.message)
}

fn failed(error: ChannelError) -> ServiceFailure {
    ServiceFailure::Failed(error.message)
}

pub async fn call(context: &Context, member: &MemberSummary, channel: &str, payload: Value) -> Result<Value, ServiceFailure> {
    if leftover::METHODS.contains(&channel) {
        let input = leftover::Input::of(channel, Some(&payload)).map_err(refused)?;
        let host = Arc::clone(&crate::channels::leftover::shared(context).0);
        let viewer = host.viewer_of(&json!({ "id": member.id, "role": member.role })).await;
        return leftover::run(&host, &viewer, input).await.map_err(failed);
    }
    let input = crm::input_of(channel, Some(&payload)).map_err(refused)?;
    let Some(app) = crate::channels::crm::app_crm(context) else {
        return Err(ServiceFailure::Failed(format!("The app does not answer {channel} yet.")));
    };
    crm::run(&app, channel, input, person(member)).await.map_err(failed)
}

/// `options.agentImport`: the import of the app for the members.
pub struct MemberImport(pub Arc<AgentImport>);

impl TeamAgentImport for MemberImport {
    fn stage<'a>(&'a self, zip: &'a [u8], owner: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.exports().stage_whole(zip.to_vec(), owner).await.map_err(failed) })
    }

    fn open<'a>(&'a self, size: u64, owner: &'a str) -> BoxFuture<'a, Result<String, ServiceFailure>> {
        Box::pin(async move { self.0.exports().open_upload(size, owner).await.map_err(failed) })
    }

    fn write<'a>(
        &'a self,
        upload_id: &'a str,
        offset: u64,
        part: &'a [u8],
        owner: &'a str,
    ) -> BoxFuture<'a, Result<u64, ServiceFailure>> {
        Box::pin(async move { self.0.exports().write_upload(upload_id, offset, part.to_vec(), owner).await.map_err(failed) })
    }

    fn stage_parts<'a>(&'a self, upload_id: &'a str, owner: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { self.0.exports().stage_parts(upload_id, owner).await.map_err(failed) })
    }

    fn apply<'a>(&'a self, input: Value, member: &'a MemberSummary) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move {
            let (token, keys, channel_keys) = contract::parse_apply(Some(&input)).map_err(refused)?;
            let caller = Caller {
                id: member.id.clone(),
                name: member.name.clone().unwrap_or_else(|| "Team member".to_owned()),
                timezone: input["timezone"].as_str().map(str::to_owned),
                revise_skills: can_administer_server(Some(member.role)),
                member_id: (!can_administer_server(Some(member.role))).then(|| member.id.clone()),
            };
            self.0.exports().apply_of(&token, &keys, &channel_keys, caller).await.map_err(failed)
        })
    }

    fn discard(&self, token: &str, owner: &str) {
        self.0.exports().discard_of(token, owner);
    }
}

/// `options.instanceTransfer`: the transfer of the app for the owner and the admins.
pub struct MemberTransfer(pub Arc<InstanceTransferChannels>);

impl TeamInstanceTransfer for MemberTransfer {
    fn call<'a>(
        &'a self,
        call: TransferCall,
        member: &'a MemberSummary,
    ) -> BoxFuture<'a, Result<TransferAnswer, ServiceFailure>> {
        let (transfer, owner) = (self.0.service(), member.id.as_str());
        let done = || Ok(Value::Null);
        Box::pin(async move {
            let value = match call {
                TransferCall::Summary => transfer.summary().await,
                TransferCall::Export(input) => {
                    let input = parse_export_input(&input).map_err(ServiceFailure::Input)?;
                    return transfer.export_whole(&input, owner).await.map(TransferAnswer::File).map_err(failed);
                }
                TransferCall::Stage(zip) => transfer.stage_whole(zip, owner).await,
                TransferCall::Apply { input, timezone } => {
                    let input = parse_apply_input(&input).map_err(ServiceFailure::Input)?;
                    let actor = json!({ "id": owner, "name": member.name.as_deref().unwrap_or("Team member") });
                    transfer.apply_for(&input, owner, timezone.as_deref(), Some(actor)).await
                }
                TransferCall::Discard(token) => {
                    transfer.discard(&token, owner);
                    done()
                }
                TransferCall::BeginUpload { size, sha256 } => transfer.begin_upload(size, &sha256, owner).await,
                TransferCall::WritePart { upload_id, index, sha256, part } => {
                    let received = transfer.write_part(&upload_id, index, &sha256, part, owner).await;
                    received.map(|bytes| json!({ "receivedBytes": bytes }))
                }
                TransferCall::FinishUpload(id) => transfer.finish_upload(&id, owner).await,
                TransferCall::AbortUpload(id) => {
                    transfer.abort_upload(&id, owner).await;
                    done()
                }
                TransferCall::BeginExport(input) => {
                    transfer.begin_export(&parse_export_input(&input).map_err(ServiceFailure::Input)?, owner).await
                }
                TransferCall::ReadPart { export_id, index } => {
                    return transfer.read_part(&export_id, index, owner).await.map(TransferAnswer::File).map_err(failed);
                }
                TransferCall::FinishExport(id) => {
                    transfer.finish_export(&id, owner);
                    done()
                }
            };
            value.map(TransferAnswer::Value).map_err(failed)
        })
    }
}

/// The person of a change, as the activity of a customer shows it.
fn person(member: &MemberSummary) -> crm::store::Actor {
    let name = member.name.as_deref().map(str::trim).filter(|name| !name.is_empty());
    let name = name.or(member.email.as_deref()).unwrap_or(&member.username);
    crm::store::Actor { kind: "person", id: Some(member.id.clone()), name: Some(js_slice(name, NAME_LIMIT)) }
}
